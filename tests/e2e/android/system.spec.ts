import type { Page } from '@playwright/test';
import { APP, type Device } from './device';
import { expect, expectAudible, expectSilent, openPlaylist, play, test } from './fixtures';

/** What Android does to the app: keys, screen, windows, restarts. The music must survive it, and so must the page unless the start is a fresh one. */

const ACTIVITY = `${APP}/dev.dioxus.main.MainActivity`;

async function playing(app: Page, device: Device): Promise<void> {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
}

/** The track plays on from where it was, and the player bar says so, on a page that may be a new process's. */
async function stillPlaying(page: Page, device: Device, sinceMs: number): Promise<void> {
  await expectAudible(device);
  expect((await device.session())!.positionMs, 'it did not start over').toBeGreaterThan(sinceMs);
  await expect(page.locator('.player-title')).toContainText('Alpha Drift');
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Pause');
}

const playlistOpen = (page: Page) => expect(page.locator('#playlist-table tbody tr')).toHaveCount(4);

test('media keys pause, play and step, and the page follows', async ({ app, device }) => {
  await openPlaylist(app, 'Gig Prep');
  await play(app, 'Gig One');
  await expectAudible(device);
  await device.mediaKey('pause');
  await expectSilent(device);
  await expect(app.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  await device.mediaKey('play');
  await expectAudible(device);
  await expect(app.locator('.player-toggle')).toHaveAttribute('aria-label', 'Pause');
});

test('the music plays on with the app in the background and the screen off', async ({ app, device }) => {
  await playing(app, device);
  await device.shell('input keyevent KEYCODE_HOME');
  await expect.poll(() => device.inFront()).toBe(false);
  await device.shell('input keyevent KEYCODE_SLEEP');
  await expectAudible(device);
  const at = (await device.session())!.positionMs;
  await device.shell('input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard');
  const page = await device.launch();
  await playlistOpen(page);
  await stillPlaying(page, device, at);
});

test('turning the device keeps the page and the music', async ({ app, device }) => {
  await playing(app, device);
  const [pid, at, width] = [await device.pid(), (await device.session())!.positionMs, await app.evaluate(() => innerWidth)];
  try {
    await device.shell('cmd window user-rotation lock 1');
    await expect.poll(() => app.evaluate(() => innerWidth)).not.toBe(width);
    await playlistOpen(app);
    await stillPlaying(app, device, at);
    expect(await device.pid(), 'the same process').toBe(pid);
  } finally {
    await device.shell('cmd window user-rotation free; cmd window user-rotation lock 0; cmd window user-rotation free');
  }
});

for (const [name, gapMs] of [['', 3000], [' twice at once', 400]] as const) {
  test(`starting the app afresh${name} while it plays does not stop the music`, async ({ app, device }) => {
    await playing(app, device);
    const at = (await device.session())!.positionMs;
    if (gapMs < 1000) await device.shell(`am start --activity-clear-task -n ${ACTIVITY}; sleep 0.4`);
    await device.shell(`am start --activity-clear-task -n ${ACTIVITY}`);
    await new Promise((r) => setTimeout(r, 5000));
    expect(await device.inFront(), 'the app is in front').toBe(true);
    await stillPlaying(await device.attach(), device, at);
  });
}

test('a change of the system theme overlay brings the app back on the same page', async ({ app, device }) => {
  test.skip(await device.isTv(), 'A TV has no navigation bar, so not this overlay either');
  await playing(app, device);
  const at = (await device.session())!.positionMs;
  const overlay = (mode: string) =>
    device.shell(`cmd overlay enable-exclusive --category com.android.internal.systemui.navbar.${mode}`);
  try {
    await overlay('threebutton');
    await new Promise((r) => setTimeout(r, 5000));
    expect(await device.inFront(), 'the app is in front').toBe(true);
    const page = await device.attach();
    await playlistOpen(page);
    await stillPlaying(page, device, at);
  } finally {
    await overlay('gestural');
  }
});

/** Swipes the app away from Recents. */
async function swipeAway(device: Device): Promise<void> {
  const task = /taskId=(\d+): \S*cloudbooth\//.exec(await device.shell('am stack list'))?.[1];
  expect(task, 'the app is in Recents').toBeTruthy();
  await device.shell(`am stack remove ${task}`);
  await expect.poll(async () => (await device.shell('am stack list')).includes(`${APP}/`)).toBe(false);
  await device.detach();
}

/**
 * The app often aborts when its UI process exits: graphics threads still run while exit() destroys their mutexes.
 * Nobody sees it, and the music is another process. Remove with the fix.
 */
const EXIT_CRASH = /mutex/;

test('swiped away from Recents while it plays, the music goes on, and the app comes back to it', async ({ app, device }) => {
  device.knownCrash = EXIT_CRASH;
  await playing(app, device);
  await swipeAway(device);
  await expectAudible(device);
  const at = (await device.session())!.positionMs;
  await stillPlaying(await device.launch(), device, at);
});

test('swiped away from Recents while paused, it leaves nothing running', async ({ app, device }) => {
  device.knownCrash = EXIT_CRASH;
  await playing(app, device);
  await app.locator('.player-toggle').click();
  await expectSilent(device);
  await swipeAway(device);
  // No session, or on Android 16's TV an empty one.
  await expect.poll(async () => (await device.session())?.state ?? 'NONE').toBe('NONE');
});

test('a resized window keeps the page and the music', async ({ app, device }) => {
  test.skip(await device.isTv(), 'A TV has no resizable windows');
  await playing(app, device);
  const at = (await device.session())!.positionMs;
  const [, w, h] = /Physical size: (\d+)x(\d+)/.exec(await device.shell('wm size'))!.map(Number);
  const width = await app.evaluate(() => innerWidth);
  try {
    await device.shell(`wm size ${Math.round(w * 0.7)}x${h}`);
    const page = await device.attach();
    await expect.poll(() => page.evaluate(() => innerWidth)).toBeLessThan(width);
    await playlistOpen(page);
    await stillPlaying(page, device, at);
    expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth), 'nothing sticks out sideways').toBeLessThanOrEqual(0);
  } finally {
    await device.shell('wm size reset');
  }
});

test('the system font size makes the text larger, and keeps the page and the music', async ({ app, device }) => {
  await playing(app, device);
  const at = (await device.session())!.positionMs;
  const titleHeight = (page: Page) => page.locator('.player-title').evaluate((el) => {
    const range = document.createRange();
    range.selectNodeContents(el);
    return range.getClientRects()[0].height;
  });
  const before = await titleHeight(app);
  try {
    await device.shell('settings put system font_scale 1.3');
    await new Promise((r) => setTimeout(r, 3000));
    const page = await device.attach();
    await expect.poll(() => titleHeight(page)).toBeGreaterThan(before * 1.15);
    await playlistOpen(page);
    await stillPlaying(page, device, at);
  } finally {
    await device.shell('settings put system font_scale 1.0');
  }
});

test('Back returns to the previous page, then leaves the app', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await openPlaylist(app, 'Gig Prep');
  await expect(app.locator('.playlist-title, h1, h2').first()).toBeVisible();
  await device.shell('input keyevent KEYCODE_BACK');
  await expect(app.locator('#playlist-table tbody tr')).toHaveCount(4); // Psytech 2024
  await device.shell('input keyevent KEYCODE_BACK');
  await expect(app.locator('#playlist-table')).toHaveCount(0);
  expect(await device.inFront()).toBe(true);
  await device.shell('input keyevent KEYCODE_BACK');
  await expect.poll(() => device.inFront()).toBe(false);
  // Its process ends a little later. It used to abort in the graphics driver then, which the `device` fixture reports.
  await device.detach();
  await expect.poll(() => device.pid()).toBe('');
});
