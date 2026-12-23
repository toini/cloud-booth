import { drive, expect, expectAudible, openPlaylist, play, row, SIGN_IN, test } from './fixtures';

/** The first start with 6,054 files and 6,238 folders in Drive: listing them all takes 7 s a page (fake-drive.mjs). */

test('on the first start a playlist is playable long before all of Drive is listed', async ({ device }) => {
  await drive.largeLibrary();
  const page = await device.launch(SIGN_IN);
  await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached();

  const asked = Date.now();
  await openPlaylist(page, 'Psytech 2024');
  await expect(row(page, 'Alpha Drift').locator('.play-button')).toBeEnabled({ timeout: 60_000 });
  const seconds = (Date.now() - asked) / 1000;
  console.log(`playable ${seconds.toFixed(1)} s after opening the playlist`);
  // One listing page alone takes 7 s: waiting for even one of them is over the budget.
  expect(seconds).toBeLessThan(6);

  await play(page, 'Alpha Drift');
  await expectAudible(device);
});
