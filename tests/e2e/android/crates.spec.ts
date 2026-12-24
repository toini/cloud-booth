import type { Page } from '@playwright/test';
import { CRATE_ID, itemKey } from '../crates-mock';
import { startFakeStore } from './fake-store';
import { drive, expect, expectAudible, SIGN_IN, test as base } from './fixtures';

/** Crates on the devices: find a track of the shipped list, hear it, judge it, open its store page. */

const PATCH_HELL = itemKey('Tengri & Jahbo', 'Patch Hell');
const patchHell = (page: Page) => page.locator(`[data-crate-item="${PATCH_HELL}"]`);
const openList = async (page: Page) => {
  await page.locator('.discover-start a[href$="discover/P"]').click();
  await page.locator(`[data-crate-chip="${CRATE_ID}"]`).click();
};

/** The judgement is in Drive. If it is not, the failure shows the app's own reason. */
const expectSaved = (page: Page) => expect.poll(async () => {
  const problem = page.locator('main .discover-warn', { hasText: 'Could not save' });
  if (await problem.count()) return `not saved: ${await problem.first().getAttribute('title')}`;
  return (await page.locator('main').textContent())?.includes('Saved to Drive') ? 'saved' : 'saving';
}).toBe('saved');

const test = base.extend<{ list: Page }>({
  /** The shipped list, with Patch Hell found in the (fake) store. */
  list: async ({ device }, use) => {
    const store = await startFakeStore();
    await drive.discoverCollection();
    const page = await device.launch({ ...SIGN_IN, server: `http://10.0.2.2:${store.port}` });
    await openList(page);
    await expectSaved(page);
    await patchHell(page).locator('[data-find-menu-toggle]').click();
    await patchHell(page).locator('[data-find-menu] [data-find]').click();
    await expect(patchHell(page)).toHaveAttribute('data-state', 'found');
    await use(page);
    store.stop();
  },
});

test('a found track plays, and a like is still there after a fresh start', async ({ list: page, device }) => {
  const card = page.locator('[data-current]');
  await expect(card.locator('[data-track-title]')).toHaveText('Patch Hell');
  await card.locator('[data-play-preview]').click();
  await expectAudible(device);
  await card.locator('[data-verdict="like"]').click();
  await expect(page.locator('[data-filter="liked"] [data-filter-count]')).toHaveAttribute('data-filter-count', '1');
  await expectSaved(page);

  await device.shell(`am force-stop ${device.app}`);
  await device.detach();
  const again = await device.launch();
  await openList(again);
  await again.locator('[data-filter="liked"]').click();
  await expect(patchHell(again)).toContainText('Liked');
});

test('a store link opens in the system browser, not in the app', async ({ list: page, device }) => {
  test.skip(await device.isTv(), 'The TV emulator has no browser, and its network cannot be cut');
  const link = patchHell(page).locator('[data-source-link]').first();
  const store = new URL((await link.getAttribute('href'))!).host;
  try {
    // Off the network first: no test reaches a real store.
    await device.shell('cmd connectivity airplane-mode enable');
    await expect.poll(() => device.online()).toBe(false);
    // Not awaited: the page is frozen behind the browser before Playwright hears that the click is done.
    void link.click({ timeout: 10_000 }).catch(() => {});
    await expect.poll(async () => (await device.adb('logcat', '-d', '-s', 'ActivityTaskManager:I'))
      .split('\n').some((l) => l.includes('android.intent.action.VIEW') && l.includes(`https://${store}/`))).toBe(true);
    await expect.poll(() => device.inFront()).toBe(false);
    await device.shell('input keyevent KEYCODE_HOME');
  } finally {
    const browser = /packageName=(\S+)/.exec(await device.shell('cmd package resolve-activity -a android.intent.action.VIEW -d https://example.com'))?.[1];
    if (browser && browser !== 'android') await device.shell(`pm clear ${browser}`); // it would load the page once back online
    await device.shell('cmd connectivity airplane-mode disable');
    await expect.poll(() => device.online(), { timeout: 30_000 }).toBe(true);
  }
  await expect(patchHell(await device.launch())).toBeVisible();
});
