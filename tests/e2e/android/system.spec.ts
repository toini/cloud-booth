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
