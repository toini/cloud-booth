import type { Page } from '@playwright/test';
import { startFakeStore } from './fake-store';
import { test as base, drive, expect, expectAudible, expectSilent, SIGN_IN } from './fixtures';

/** Discover on the devices: a label's releases, and the store's previews through the app's own player. */

type Store = Awaited<ReturnType<typeof startFakeStore>>;

const test = base.extend<{ store: Store; listen: Page }>({
  store: async ({}, use) => {
    const store = await startFakeStore();
    await use(store);
    store.stop();
  },
  /** Watching Carnivor Records, at the first card of the Listen queue. */
  listen: async ({ device, store }, use) => {
    await drive.discoverCollection();
    const page = await device.launch({ ...SIGN_IN, server: `http://10.0.2.2:${store.port}` });
    await page.locator('.discover-start a[href$="discover/H"]').click();
    await page.locator('[data-tab="seeds"]').click();
    // On the starter list, and heard through a day later than anything in the fixtures.
    const label = page.locator('tr[data-seed="Carnivor Records"]');
    const heardThrough = label.locator('[data-watermark]');
    // The starter list is being saved at first; the page is drawn again then, and would drop what was typed.
    await expect(page.locator('main')).toContainText('Saved to Drive');
    await heardThrough.click();
    await heardThrough.fill('2019-01-01');
    await heardThrough.dispatchEvent('change');
    await expect(heardThrough).toHaveValue('2019-01-01');
    await label.locator('[data-refresh]').click();
    await expect(page.locator('[data-refresh-report]')).toContainText('1 new release queued (2 tracks)');
    await page.locator('[data-tab="listen"]').click();
    await expect(card(page)).toHaveText('Internal Motion (Original Mix)');
    await use(page);
  },
});

const card = (page: Page) => page.locator('[data-current] [data-track-title]');

test('a store preview plays, and pauses', async ({ listen: page, device, store }) => {
  await page.locator('[data-play-preview]').click();
  await expect(page.locator('.player-title')).toContainText('Internal Motion (Original Mix)');
  await expectAudible(device);
  expect(store.previews[0]).toBe('/api/proxy/discover/bandcamp/776289323');
  expect((await device.session())?.title).toContain('Internal Motion');

  await page.locator('[data-play-preview]').click();
  await expectSilent(device);
});

test('a verdict plays the next preview, and is still there after a fresh start', async ({ listen: page, device }) => {
  await page.locator('[data-play-preview]').click();
  await expectAudible(device);
  await page.locator('[data-verdict="like"]').click();
  await expect(card(page)).toHaveText('Burnt Side (Original Mix)');
  await expect(page.locator('.player-title')).toContainText('Burnt Side (Original Mix)');
  await expectAudible(device);
  // A liked track is on the shortlist's list of tracks to decide on.
  await page.locator('[data-tab="shortlist"]').click();
  await expect(page.locator('main')).toContainText('Internal Motion (Original Mix)');
  await expect(page.locator('main')).toContainText('Saved to Drive');

  await device.shell(`am force-stop ${device.app}`);
  await device.detach();
  const again = await device.launch();
  await again.locator('.discover-start a[href$="discover/H"]').click();
  await again.locator('[data-tab="shortlist"]').click();
  await expect(again.locator('main')).toContainText('Internal Motion (Original Mix)');
});
