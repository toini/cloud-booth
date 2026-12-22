import type { Page } from '@playwright/test';
import type { Device } from './device';
import { drive, expect, expectAudible, expectPosition, expectSilent, openPlaylist, play, row, seekTo, SIGN_IN, test } from './fixtures';

/** The library pages, and what the app remembers after it was closed. The pages' details are the web suite's. */

/** Closed for good (the music with it) and opened again, still signed in. */
async function restart(device: Device): Promise<Page> {
  await device.shell(`am force-stop ${device.app}`);
  await device.detach();
  const page = await device.launch();
  await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached();
  return page;
}

const titles = (page: Page) => page.locator('#playlist-table tbody tr .cell-title').allTextContents();
const header = (page: Page, col: string) => page.locator(`#playlist-table thead th[data-col="${col}"]`);
const openSidebar = async (page: Page) => {
  const toggle = page.locator('.sidebar-toggle');
  if (await toggle.isVisible()) await toggle.click();
};

test('the last track comes back paused where it was, and plays on from there', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Beta Pulse');
  await expectAudible(device);
  await seekTo(app, 0.5);
  await expectPosition(device, 80, 110);
  // The position is saved every 5 s, and not on pause.
  await expectPosition(device, 97, 125);
  await app.locator('.player-toggle').click();
  await expectSilent(device);

  const page = await restart(device);
  await expect(page.locator('.player-title')).toContainText('Beta Pulse');
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  await page.locator('.player-toggle').click();
  await expectAudible(device);
  await expectPosition(device, 88, 140);
});

test('a playlist keeps its sorting and its columns after a restart', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await header(app, 'title').click();
  await expect(header(app, 'title')).toHaveAttribute('aria-sort', 'ascending');
  await header(app, 'title').click();
  await expect(header(app, 'title')).toHaveAttribute('aria-sort', 'descending');
  const sorted = await titles(app);
  expect(sorted).toEqual([...sorted].sort().reverse());

  await expect(header(app, 'folder')).toHaveCount(0);
  await app.getByRole('button', { name: 'Columns' }).click();
  await app.getByRole('group', { name: 'Visible columns' }).getByRole('checkbox', { name: 'Folder', exact: true }).check();
  await expect(header(app, 'folder')).toBeAttached();

  const page = await restart(device);
  await openPlaylist(page, 'Psytech 2024');
  await expect(header(page, 'title')).toHaveAttribute('aria-sort', 'descending');
  expect(await titles(page)).toEqual(sorted);
  await expect(header(page, 'folder')).toBeAttached();
});

test('a folder closed in the sidebar stays closed after a restart', async ({ app, device }) => {
  const archive = (page: Page) => page.locator('details[data-folder="Archive"]');
  const isOpen = (page: Page) => archive(page).evaluate((el) => (el as HTMLDetailsElement).open);
  await openSidebar(app);
  await expect.poll(() => isOpen(app)).toBe(true);
  await archive(app).locator('summary').click();
  await expect.poll(() => isOpen(app)).toBe(false);
  const page = await restart(device);
  await expect.poll(() => isOpen(page)).toBe(false);
});

test('a recording opens to the playlist built for its set', async ({ app }) => {
  await openPlaylist(app, 'Recorded sets');
  await row(app, 'Z11-3 2021-09-17').locator('.expander').click();
  await expect(app.locator('.set-tracklist li')).toHaveCount(2);
});

test('the player bar stays, and the music plays on, while browsing', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
  await openPlaylist(app, 'Gig Prep');
  await expect(app.locator('.player-title')).toContainText('Alpha Drift');
  await expect(app.locator('.player-toggle')).toHaveAttribute('aria-label', 'Pause');
  await expectAudible(device);
});

const online = async (device: Device) => (await device.shell('ping -c 1 -W 1 10.0.2.2 || true')).includes('1 received');

test('the music plays on through a network drop, and the next track plays when the network is back', async ({ app, device }) => {
  test.skip(await device.isTv(), 'The TV emulator is on Ethernet, which airplane mode leaves on');
  await openPlaylist(app, 'Psytech 2024');
  await play(app, 'Alpha Drift');
  await expectAudible(device);
  try {
    await device.shell('cmd connectivity airplane-mode enable');
    await expect.poll(() => online(device), 'the network is gone').toBe(false);
    await new Promise((r) => setTimeout(r, 15_000));
    await expectAudible(device);
  } finally {
    await device.shell('cmd connectivity airplane-mode disable');
  }
  await expect.poll(() => online(device), { timeout: 30_000 }).toBe(true);
  await play(app, 'Gamma Echo');
  await expectAudible(device);
});

test('a Drive that fails gives a readable error, not an empty page', async ({ device }) => {
  await drive.fail(500);
  const page = await device.launch(SIGN_IN);
  const banner = page.locator('.error-banner');
  await expect(banner).toBeVisible({ timeout: 40_000 });
  await expect(banner).toContainText('Could not load collection.nml');
  await banner.getByRole('button', { name: /show details/i }).click();
  await expect(page.locator('.error-detail')).toContainText('500');

  await drive.fail(0);
  await restart(device);
});
