import { test as base, expect, type Page } from '@playwright/test';
import { Device } from './device';

/** The emulator's name for the machine it runs on: no `adb reverse`, which an adb restart would drop. */
const HOST = 'http://10.0.2.2';

/** What the development sign-in takes: the local server, the fake user's token and the fake Drive. */
export const SIGN_IN = {
  server: `${HOST}:${process.env.ANDROID_E2E_SERVER_PORT}`,
  token: 'fixture-access-token',
  drive: `${HOST}:${process.env.ANDROID_E2E_DRIVE_PORT}`,
};

export const test = base.extend<{ device: Device; app: Page }>({
  /** The emulator with the app's data cleared. A crash of the app during the test fails it. */
  device: async ({}, use, info) => {
    const device = new Device(process.env.ANDROID_SERIAL ?? '');
    await device.reset();
    await use(device);
    if (info.status !== info.expectedStatus) {
      await info.attach('screen', { body: await device.screenshot(), contentType: 'image/png' });
      await info.attach('logcat', { body: await device.adb('logcat', '-d', '-t', '3000'), contentType: 'text/plain' });
    }
    const crashes = await device.crashes();
    await device.detach();
    expect(crashes, 'the app crashed').toBe('');
  },
  /** The app started and signed in, at the collection. */
  app: async ({ device }, use) => {
    const page = await device.launch(SIGN_IN);
    await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached();
    await use(page);
  },
});

export { expect };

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
    await new Promise((r) => setTimeout(r, 2000));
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
  await expect.poll(async () => (await device.session())?.state ?? 'NONE').not.toBe('PLAYING');
  const before = await device.session();
  await new Promise((r) => setTimeout(r, 1500));
  const [after, output] = [await device.session(), await device.output()];
  expect(after?.positionMs).toBe(before?.positionMs);
  expect(output, 'an audio track is still active').toBeNull();
}
