import type { Page } from '@playwright/test';
import type { Device } from './device';
import { expect, expectAudible, openPlaylist, play, test } from './fixtures';

/** The pages on this device's own screen, with the app's own insets: the web's specs set a viewport, which has none. */

/** Controls that stick out of the screen or lie under something else, and how far the page runs out sideways. */
const misplaced = (page: Page) => page.evaluate(() => {
  const found: string[] = [];
  const sideways = document.documentElement.scrollWidth - innerWidth;
  if (sideways > 0) found.push(`the page is ${sideways} px too wide`);
  const controls = document.querySelectorAll<HTMLElement>('.top-row a, .top-row button, .player-transport button, .player-modes button, .player-title');
  for (const el of controls) {
    const r = el.getBoundingClientRect();
    if (!el.checkVisibility() || r.width === 0) continue;
    const name = `${el.getAttribute('aria-label') ?? el.textContent?.trim()} at ${[r.left, r.top, r.right, r.bottom].map(Math.round)}`;
    if (r.left < -1 || r.top < -1 || r.right > innerWidth + 1 || r.bottom > innerHeight + 1) found.push(`off the screen: ${name}`);
    const top = document.elementFromPoint((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    if (top && !el.contains(top) && !top.contains(el)) found.push(`under .${top.className}: ${name}`);
  }
  return found;
});

async function turn(device: Device, page: Page, side: 'upright' | 'on its side'): Promise<Page> {
  const [, w, h] = /Physical size: (\d+)x(\d+)/.exec(await device.shell('wm size'))!.map(Number);
  const wide = side === 'on its side';
  await device.shell(`cmd window user-rotation lock ${wide === w > h ? 0 : 1}`);
  await expect.poll(() => page.evaluate(() => innerWidth > innerHeight).catch(() => undefined), side).toBe(wide);
  return page;
}

test('upright and on its side, every control is on the screen and nothing covers it', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
  const sides = (await device.isTv()) ? (['on its side'] as const) : (['upright', 'on its side'] as const);
  try {
    for (const side of sides) {
      await turn(device, app, side);
      await expect(app.locator('.player-toggle')).toBeVisible();
      await expect.poll(() => misplaced(app), `the playlist, ${side}`).toEqual([]);
      // The last row scrolls clear of the player bar.
      const last = app.locator('#playlist-table tbody tr').last();
      await last.evaluate((el) => {
        for (let p: Element | null = el; p; p = p.parentElement) p.scrollTop = p.scrollHeight;
      });
      const hidden = async () => {
        const [end, bar] = await Promise.all([last.boundingBox(), app.locator('.player-bar').boundingBox()]);
        // On its side a tablet has the player as a panel beside the list, not as a bar under it.
        const beside = bar!.height > (await app.evaluate(() => innerHeight)) / 2;
        return beside ? 0 : Math.max(0, Math.round(end!.y + end!.height - bar!.y));
      };
      await expect.poll(hidden, { timeout: 5000, message: `px of the last row under the player bar, ${side}` }).toBeLessThanOrEqual(1);
    }
  } finally {
    await device.shell('cmd window user-rotation lock 0; cmd window user-rotation free');
  }
});

test('the sign-in page calls the app Cloud Booth', async ({ device }) => {
  const signIn = await device.launch();
  await expect(signIn.getByText('CLOUD BOOTH', { exact: true }).first()).toBeVisible();
});

test('signed in, the name is in the header, the drawer and the page title', async ({ app }) => {
  await openPlaylist(app, 'Psytech 2024');
  await expect(app).toHaveTitle('Psytech 2024 · Cloud Booth');
  const top = app.locator('.top-brand-logo');
  if (await top.isVisible()) {
    await expect(top).toHaveText('CLOUD BOOTH');
    await app.locator('.sidebar-toggle').click();
  }
  await expect(app.locator('.traktor-logo h4')).toBeVisible();
  await expect(app.locator('.traktor-logo h4')).toHaveText('CLOUD BOOTH');
});
