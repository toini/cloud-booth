import type { Locator, Page } from '@playwright/test';
import type { Device } from './device';
import { expect, expectAudible, expectSilent, openPlaylist, play, row, test } from './fixtures';

/** Google TV: everything with the remote, no touch (docs/specs/ux-devices.md, "Google TV"). */

test.beforeEach(async ({ device }) => test.skip(!(await device.isTv()), 'Needs a TV'));

const focused = (l: Locator) => l.evaluate((el) => el === document.activeElement);

/** Presses `key` until `target` has the focus, as a person would. */
async function walkTo(page: Page, device: Device, key: string, target: Locator, most = 25): Promise<void> {
  await expect(target).toBeAttached();
  for (let i = 0; i < most; i++) {
    if (await focused(target)) return;
    await device.key(key);
    await page.waitForTimeout(150);
  }
  const at = await page.evaluate(() => document.activeElement?.outerHTML.slice(0, 200));
  expect(await focused(target), `${key} reaches ${target}; the focus is on ${at}`).toBe(true);
}

test('the remote alone opens a playlist, plays a track and goes back', async ({ app, device }) => {
  await expect.poll(() => focused(app.locator('.sidebar-toggle'))).toBe(true);
  await device.key('DPAD_CENTER');
  const link = app.locator('.folder-tree a', { hasText: 'Psytech 2024' }).first();
  await walkTo(app, device, 'DPAD_DOWN', link, 40);
  await device.key('DPAD_CENTER');

  // A list opens with the focus on its first row.
  const first = row(app, 'Alpha Drift').locator('.play-button');
  await expect.poll(() => focused(first)).toBe(true);
  await device.key('DPAD_CENTER');
  await expect(app.locator('.player-title')).toContainText('Alpha Drift');
  await expectAudible(device);
  // Playback must not take the focus from the row.
  expect(await focused(first)).toBe(true);

  await device.key('BACK');
  await expect(app.locator('#playlist-table')).toHaveCount(0);
  expect(await device.inFront()).toBe(true);
  await expectAudible(device);
});

test('the remote reaches the player bar and pauses there', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
  await row(app, 'Alpha Drift').locator('.play-button').focus();
  await walkTo(app, device, 'DPAD_DOWN', app.locator('.player-toggle'));
  await device.key('DPAD_CENTER');
  await expectSilent(device);
  await device.key('DPAD_CENTER');
  await expectAudible(device);
});

test('text and controls stay inside the 5% overscan margin', async ({ app }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  const outside = await app.evaluate(() => {
    const [w, h] = [innerWidth, innerHeight];
    const controls = [...document.querySelectorAll<HTMLElement>('main button, main a, .player button, .sidebar-toggle')];
    return controls
      .filter((el) => el.checkVisibility())
      .map((el) => ({ name: el.getAttribute('aria-label') ?? el.textContent?.trim() ?? '', r: el.getBoundingClientRect() }))
      // Rows below the fold scroll into view.
      .filter(({ r }) => r.width > 0 && r.top < h && r.bottom > 0)
      .filter(({ r }) => r.left < w * 0.05 - 1 || r.right > w * 0.95 + 1 || r.top < h * 0.05 - 1)
      .map(({ name, r }) => `${name} ${Math.round(r.left)},${Math.round(r.top)},${Math.round(r.right)},${Math.round(r.bottom)}`);
  });
  expect(outside).toEqual([]);
});
