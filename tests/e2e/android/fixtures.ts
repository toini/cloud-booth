import { writeFile } from 'node:fs/promises';
import { test as base, expect, request, type Page, type TestInfo } from '@playwright/test';
import { Device } from './device';

/** The emulator's name for the machine it runs on: no `adb reverse`, which an adb restart would drop. */
const HOST = 'http://10.0.2.2';

/** What the development sign-in takes: the local server, the fake user's token and the fake Drive. */
export const SIGN_IN = {
  server: `${HOST}:${process.env.ANDROID_E2E_SERVER_PORT}`,
  token: 'fixture-access-token',
  drive: `${HOST}:${process.env.ANDROID_E2E_DRIVE_PORT}`,
};

/** Prepares a device, and at the end keeps its screen and log if the test failed. A crash of the app fails the test. */
export async function withDevice<D extends Device>(device: D, use: (d: D) => Promise<void>, info: TestInfo): Promise<void> {
  await device.reset();
  await drive.reset();
  await google.reset();
  // The server keeps the Spotify connection per person: a cleared app would still be connected.
  await fetch(`http://127.0.0.1:${process.env.ANDROID_E2E_FIRESTORE_PORT}/__control/reset`);
  await use(device);
  if (info.status !== info.expectedStatus) {
    const files = { 'screen.png': await device.screenshot(), 'logcat.txt': await device.adb('logcat', '-d') };
    for (const [name, body] of Object.entries(files)) {
      await writeFile(info.outputPath(name), body);
      await info.attach(name, { path: info.outputPath(name) });
    }
  }
  const crashes = await device.crashes();
  await device.detach();
  expect(crashes, 'the app crashed').toBe('');
}

export const test = base.extend<{ device: Device; app: Page }>({
  /** The emulator with the app's data cleared. */
  device: async ({}, use, info) => withDevice(new Device(process.env.ANDROID_SERIAL ?? ''), use, info),
  /** The app started and signed in, at the collection. */
  app: async ({ device }, use) => {
    const page = await device.launch(SIGN_IN);
    await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached();
    await use(page);
  },
});

/** Steers the fake Google (fake-google.mjs), whose tokens a paired device gets. */
export const google = {
  url: (path: string) => `http://127.0.0.1:${process.env.ANDROID_E2E_GOOGLE_PORT}/__control/${path}`,
  /** The tokens it gives live this long. The server keeps one until 5 minutes before its end. */
  tokensLive: async (seconds: number) => void (await fetch(google.url(`expires-in?s=${seconds}`))),
  /** Every renewal from now on gives this one of the two tokens. */
  renewWith: async (index: number) => void (await fetch(google.url(`only?index=${index}`))),
  /** As at myaccount.google.com: no token can be renewed any more. */
  revokeAll: async () => void (await fetch(google.url('revoke-all'))),
  reset: async () => void (await fetch(google.url('reset'))),
  refreshes: async () => ((await (await fetch(google.url('state'))).json()) as { refreshes: number }).refreshes,
};

/** Starts the app and asks for a pairing code; `approvePairing` then signs it in. */
export async function askForCode(device: Device): Promise<{ page: Page; code: string }> {
  const page = await device.launch();
  await page.locator('.dev-sign-in summary').click();
  await fillIn(page, 'Server URL', SIGN_IN.server);
  await fillIn(page, 'Drive API base', SIGN_IN.drive);
  await page.getByRole('button', { name: 'Pair with this server' }).click();
  return { page, code: (await page.locator('.pair-code').textContent())!.trim() };
}

/** Approves a pairing code as the website does: signed in with the code flow, then the approve page's form. */
export async function approvePairing(code: string): Promise<void> {
  const origin = `http://localhost:${process.env.ANDROID_E2E_SERVER_PORT}`;
  const browser = await request.newContext({ baseURL: origin, extraHTTPHeaders: { Origin: origin } });
  const signedIn = await browser.post('/api/auth/code', {
    headers: { 'X-Requested-With': 'XMLHttpRequest' },
    data: { code: 'code-toni' },
  });
  expect(signedIn.status()).toBe(200);
  const approved = await browser.post('/api/auth/pair/approve', { form: { code } });
  expect(await approved.text()).toContain('Paired');
  await browser.dispose();
}

export { expect };

/**
 * Fills a field of the sign-in form. On a TV the app moves the focus back when no key or press moved it, which can
 * happen in the middle of a fill and leave the old text in front of the new: so press first, look, and fill again.
 */
export async function fillIn(page: Page, label: string, value: string): Promise<void> {
  const field = page.getByLabel(label);
  await expect(async () => {
    await field.click();
    await field.fill(value);
    await expect(field).toHaveValue(value, { timeout: 500 });
  }).toPass({ timeout: 15_000 });
}

/** Opens a playlist from the sidebar, which is a drawer on a phone and docked on a tablet. */
export async function openPlaylist(page: Page, name: string): Promise<void> {
  const link = page.locator('.folder-tree a', { hasText: name }).first();
  const toggle = page.locator('.sidebar-toggle');
  if (await toggle.isVisible()) await toggle.click();
  await link.click();
  await expect(page.locator('tbody tr').first()).toBeVisible();
}

/**
 * Sound is coming out and playback moves on: the mixer takes frames from the app at about real time, the output is
 * not silent, and the position the system shows advances. A play button that merely changed its icon fails this.
 */
export async function expectAudible(device: Device): Promise<void> {
  await expect.poll(async () => (await device.session())?.state).toBe('PLAYING');
  await expect(async () => {
    const [before, at] = [await device.output(), Date.now()];
    const start = await device.session();
    // The session reports its position every 3 s: a shorter wait can see the same report twice.
    await new Promise((r) => setTimeout(r, 3500));
    const [after, elapsed] = [await device.output(), (Date.now() - at) / 1000];
    const end = await device.session();
    expect(before, 'no active audio track').not.toBeNull();
    expect(after, 'no active audio track').not.toBeNull();
    const rate = (after!.frames - before!.frames) / elapsed;
    expect(rate, 'frames per second the mixer took').toBeGreaterThan(20_000);
    expect(Math.max(...after!.power.slice(-20)), 'output power over the last second (dBFS)').toBeGreaterThan(-80);
    expect(end!.positionMs - start!.positionMs, 'position moved (ms)').toBeGreaterThan(1000);
  }).toPass({ timeout: 30_000 });
}

/** Nothing plays: the session is not playing, and its position stands still. */
export async function expectSilent(device: Device): Promise<void> {
  // Buffering is not silence: after a seek the track plays on.
  await expect.poll(async () => (await device.session())?.state ?? 'NONE').not.toMatch(/PLAYING|BUFFERING/);
  const [before, heard] = [await device.session(), await device.output()];
  await new Promise((r) => setTimeout(r, 1500));
  const [after, output] = [await device.session(), await device.output()];
  expect(after?.positionMs).toBe(before?.positionMs);
  // Android 13 can keep a paused track in its list of active ones: what counts is that it takes no more sound.
  if (output) expect(output.frames, 'the audio output still takes sound').toBe(heard?.frames);
}

/**
 * The fake Drive's two tracks to mix, the first of them just started: the mix begins 32 seconds into it, keeps the level of the
 * sound (each track alone would fade), and the second one comes in at `from` seconds and plays on. Timed by the sound played, not by the clock: an
 * emulator can take seconds to start its output.
 */
export async function expectMix(device: Device, first: string, second: string, from = 0): Promise<void> {
  const title = async () => (await device.session())?.title;
  const played = async () => ((await device.output())?.frames ?? 0) / 48_000;
  await expect.poll(title).toBe(first);
  await expect.poll(played, { timeout: 80_000 }).toBeGreaterThan(28);
  const level = async () => (await device.output())?.power.slice(-10) ?? [-Infinity];
  const before = Math.min(...(await level())); // depends on the device's volume
  await expect.poll(title, { timeout: 20_000, intervals: [200] }).toBe(second);
  const at = await played();
  expect(at, 'seconds played when the mix began').toBeGreaterThan(31.5);
  expect(at, 'seconds played when the mix began').toBeLessThan(35);

  const positions: number[] = [];
  let quietest = before;
  // The level is one value a second on newer Android, which hides a short hole. breaks() sees every 50 ms, but only the last ten
  // seconds: once in the middle and once at the end.
  let checkedMiddle = false;
  while ((await played()) < at + 12) { // the mix lasts 8
    positions.push((await device.session())?.positionMs ?? -1);
    quietest = Math.min(quietest, ...(await level()));
    if (!checkedMiddle && (await played()) > at + 6) {
      checkedMiddle = true;
      expect(await device.breaks(), 'holes in the first half of the mix').toEqual([]);
    }
    await new Promise((r) => setTimeout(r, 500));
  }
  expect(await device.breaks(), 'holes in the second half of the mix').toEqual([]);
  expect(quietest - before, 'how far the level drops in the mix, in dB').toBeGreaterThan(-3);
  expect(positions, 'the position only grows').toEqual([...positions].sort((a, b) => a - b));
  expect(positions[0] / 1000, 'where the second track came in').toBeGreaterThanOrEqual(from);
  expect(positions[0] / 1000, 'where the second track came in').toBeLessThan(from + 3);
  expect(positions.at(-1)! / 1000).toBeGreaterThan(from + 5);
  const log = await device.shell('logcat -d -s EnginePlayer');
  const mixed = log.slice(log.lastIndexOf('BEAT_MATCHED from'));
  expect(mixed, 'mixed on the beat').toContain('BEAT_MATCHED from');
  expect(mixed, 'no jump in the new track').not.toContain('seek to');
}

/** The table row of a track, by its title. */
export const row = (page: Page, title: string) => page.locator('#playlist-table tbody tr', { hasText: title }).first();

export async function play(page: Page, title: string): Promise<void> {
  await row(page, title).locator('.play-button').click();
  await expect(page.locator('.player-title')).toContainText(title);
}

/** Playback has reached a place in the track, by the system's media session. */
export async function expectPosition(device: Device, fromS: number, toS: number): Promise<void> {
  await expect.poll(async () => (await device.session())?.positionMs ?? -1).toBeGreaterThanOrEqual(fromS * 1000);
  expect((await device.session())!.positionMs).toBeLessThan(toS * 1000);
}

/** Presses the waveform (or the plain seek bar) at a fraction of the track. */
export async function seekTo(page: Page, fraction: number): Promise<void> {
  const box = (await page.locator('.waveform-canvas, .player-seek').first().boundingBox())!;
  await page.mouse.click(box.x + box.width * fraction, box.y + box.height / 2);
}

/** The fake Drive's record of the bytes it sent of a file since the last reset. */
export const drive = {
  url: (path: string) => `http://127.0.0.1:${process.env.ANDROID_E2E_DRIVE_PORT}/__control/${path}`,
  reset: async () => void (await fetch(drive.url('reset'), { method: 'POST' })),
  delayCollection: async (ms: number) => void (await fetch(drive.url(`nml-delay?ms=${ms}`), { method: 'POST' })),
  fail: async (status: number) => void (await fetch(drive.url(`fail?status=${status}`), { method: 'POST' })),
  /** Which of the two tokens the app used last, and the end of one of them. */
  tokenInUse: async () => ((await (await fetch(drive.url('token'))).json()) as { index: number }).index,
  expireToken: async (index: number) => void (await fetch(drive.url(`expire-token?index=${index}`), { method: 'POST' })),
  /** Traktor saved the collection again, with "Psytech 2024" renamed. */
  editCollection: async () => void (await fetch(drive.url('edit-collection'), { method: 'POST' })),
  largeLibrary: async () => void (await fetch(drive.url('large-library'), { method: 'POST' })),
  largeCollection: async () => void (await fetch(drive.url('large-collection'), { method: 'POST' })),
  discoverCollection: async () => void (await fetch(drive.url('discover-collection'), { method: 'POST' })),
  bytesOf: async (id: string) => {
    const all = (await (await fetch(drive.url('requests'))).json()) as { id: string; bytes: number }[];
    return all.filter((r) => r.id === id).reduce((sum, r) => sum + r.bytes, 0);
  },
};
