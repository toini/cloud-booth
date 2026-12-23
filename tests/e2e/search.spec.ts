import { test, expect, type Page } from '@playwright/test';
import { mockDrive, seedToken, type MockOptions } from './drive-mock';
import { LARGE_FOLDERS, largeDriveFiles, largeNml } from './large-fixture';

/**
 * The search page: one box over the loaded collection, tracks and playlists apart. What matches and in which order
 * is tested in crates/core/src/search.rs; this is the page around it.
 */

const input = (page: Page) => page.locator('.search-input');
const tracks = (page: Page) => page.locator('.search-track .search-title');
const playlists = (page: Page) => page.locator('.search-playlist .search-title');
const track = (page: Page, title: string) => page.locator('.search-track')
  .filter({ has: page.locator('.search-title', { hasText: new RegExp(`^${title.replace(/[()]/g, '\\$&')}$`) }) });

async function open(page: Page, options: MockOptions = {}) {
  await mockDrive(page, options);
  await seedToken(page);
  await page.goto('/music');
  await page.locator('.search-link').click();
  await expect(input(page)).toBeFocused();
}

test('finds tracks and playlists as you type, by name and by metadata', async ({ page }) => {
  await open(page);
  await expect(page.locator('.search-hints')).toBeVisible();

  await page.keyboard.type('drift alpha');
  await expect(tracks(page)).toHaveText(['Alpha Drift', 'Alpha Drift (Archive Cut)']);
  await expect(track(page, 'Alpha Drift').locator('.search-detail')).toHaveText('Test Artist One · Fixture Album · Fixture Label');
  await expect(track(page, 'Alpha Drift').locator('.search-facts')).toContainText('128 BPM');

  await input(page).fill('gig night');
  await expect(playlists(page).first()).toHaveText('Gig Night');

  // By genre and tempo; the playlists are the ones that hold them.
  await input(page).fill('psytech bpm:<130');
  await expect(tracks(page)).toHaveText(['Alpha Drift', 'Beta Pulse']);
  await expect(page.locator('.search-playlist').filter({ hasText: 'Psytech 2024' })).toContainText('2 of 4 tracks match');

  // A playlist's own name goes above the tracks, what holds them below.
  await expect(page.locator('.search-results h2')).toHaveText(['Tracks', 'In these playlists']);
  await input(page).fill('gig');
  await expect(page.locator('.search-results h2')).toHaveText(['Playlists', 'Tracks']);

  await input(page).fill('');
  await expect(page.locator('.search-hints')).toBeVisible();
});

test('accents and small typos are forgiven, and a miss says so', async ({ page }) => {
  await open(page);
  await input(page).fill('cafe áccent');
  await expect(tracks(page)).toHaveText(['Cafe Accent']);
  await expect(page.locator('.search-status')).not.toContainText('Close');

  await input(page).fill('gamma ehco');
  await expect(tracks(page)).toHaveText(['Gamma Echo']);
  await expect(page.locator('.search-status')).toContainText('No exact match');

  await input(page).fill('qqqqqq');
  await expect(page.locator('.search-status')).toHaveText('Nothing in your collection matches.');
  await expect(page.locator('.search-results')).toBeEmpty();
});

test('a track without a file in Drive is found and marked', async ({ page }) => {
  await open(page);
  await input(page).fill('epsilon');
  await expect(tracks(page)).toHaveText(['Epsilon Local Only']);
  await expect(page.locator('.search-track .missing-marker')).toBeVisible();
  await expect(page.locator('.search-track .play-button')).toHaveCount(0);
});

test('a playlist opens, and Back returns to the results', async ({ page }) => {
  await open(page);
  await input(page).fill('psytech 2024');
  await page.locator('.search-playlist-link').first().click();
  await expect(page.locator('h1.playlist-title')).toHaveText('Psytech 2024');
  await expect(page.locator('#playlist-table tbody tr')).toHaveCount(4);

  await page.goBack();
  await expect(input(page)).toHaveValue('psytech 2024');
  await expect(playlists(page).first()).toHaveText('Psytech 2024');

  // Opened anew, it starts empty.
  await page.goto('/music');
  await page.locator('.search-link').click();
  await expect(input(page)).toHaveValue('');
});

test('a result plays, and typing on changes neither the row nor what comes next', async ({ page }) => {
  await open(page);
  await input(page).fill('alpha');
  const play = track(page, 'Alpha Drift').locator('.play-button');
  await play.click();
  await expect(play).toHaveAttribute('data-state', 'playing');
  await expect(page.locator('.player-title')).toContainText('Alpha Drift');

  await input(page).fill('alpha fixture');
  await expect(tracks(page)).toHaveText(['Alpha Drift']);
  // Past the pause in typing after which these results could take over the queue.
  await page.waitForTimeout(600);
  await expect(page.locator('.search-track')).toHaveClass(/currently-playing/);
  await expect(page.locator('.player-step').last()).toBeEnabled();

  // The same row: it pauses, it does not start over.
  await play.click();
  await expect(play).toHaveAttribute('data-state', 'idle');

  await page.locator('.player-step').last().click();
  await expect(page.locator('.player-title')).toContainText('Archive Cut');
});

test('works from the keyboard alone', async ({ page }) => {
  await mockDrive(page);
  await seedToken(page);
  await page.goto('/music');
  await expect(page.locator('a.tree-row').first()).toBeVisible();

  await page.keyboard.press('/');
  await expect(input(page)).toBeFocused();
  // In the box "/" is a letter like any other.
  await page.keyboard.type('delta/unlisted');
  await expect(tracks(page)).toHaveText(['Delta Unlisted']);
  await expect(page.locator('.search-track .play-button')).toBeEnabled();
  await page.keyboard.press('Enter');
  await expect(page.locator('.search-track .play-button')).toBeFocused();
  await page.keyboard.press('Enter');
  await expect(page.locator('.player-title')).toContainText('Delta Unlisted');

  await page.keyboard.press('Control+k');
  await expect(input(page)).toBeFocused();
});

test('what is searched for stays on the device', async ({ page }) => {
  const seen: string[] = [];
  page.on('request', (r) => seen.push(`${r.url()} ${r.postData() ?? ''}`));
  page.on('console', (m) => seen.push(m.text()));
  await open(page);
  // Words no track has, so that they can only come from the box.
  await page.keyboard.type('alhpa drfit');
  await expect(tracks(page).first()).toHaveText('Alpha Drift');
  await track(page, 'Alpha Drift').locator('.play-button').click();
  await expect(page.locator('.player-title')).toContainText('Alpha Drift');
  await page.waitForTimeout(600);

  const kept = await page.evaluate(() => JSON.stringify([location.href, document.title, { ...localStorage }, { ...sessionStorage }]));
  expect(seen.length).toBeGreaterThan(5);
  for (const text of [...seen, kept]) expect(text).not.toMatch(/alhpa|drfit/i);
});

for (const [device, width, height] of [
  ['small phone', 360, 740], ['phone', 384, 780], ['tablet upright', 800, 1224], ['tablet on its side', 1280, 744], ['TV', 960, 540],
] as const) {
  test(`fits the screen, and leaves the header its other buttons: ${device}`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await mockDrive(page);
    await seedToken(page);
    await page.goto('/music');
    if (device === 'TV') {
      await page.addStyleTag({ path: '../../crates/app/src/android/shared.css' });
      await page.evaluate(() => document.body.classList.add('cb-shared', 'tv'));
    }
    await expect(page.locator('.search-link')).toBeVisible();
    // A field here would keep the TV remote's Left and Right (nav.js).
    await expect(page.locator('.top-row input')).toHaveCount(0);

    const header = await page.locator('.top-row').evaluate((row) => {
      const boxes = [...row.querySelectorAll('.sidebar-toggle, .top-brand-logo, .search-link, .remote-toggle, .cast-button, .link-button')]
        .map((el) => {
          const range = document.createRange();
          range.selectNodeContents(el);
          const r = el.matches('.top-brand-logo') ? range.getBoundingClientRect() : el.getBoundingClientRect();
          return { name: el.className, left: r.left, right: r.right, top: r.top, bottom: r.bottom };
        })
        .filter((b) => b.right > b.left).sort((a, b) => a.left - b.left);
      return { boxes, width: innerWidth };
    });
    for (const [i, box] of header.boxes.entries()) {
      expect(box.right, `${box.name} ends on the screen`).toBeLessThanOrEqual(header.width);
      // On a phone the search has a row of its own.
      for (const other of header.boxes.slice(0, i).filter((o) => o.top < box.bottom && o.bottom > box.top)) {
        expect(box.left, `${box.name} is clear of ${other.name}`).toBeGreaterThanOrEqual(other.right - 1);
      }
    }
    if (process.env.SEARCH_SHOTS_DIR) {
      await page.screenshot({ path: `${process.env.SEARCH_SHOTS_DIR}/header-${device.replace(/ /g, '-')}.png` });
    }

    await page.locator('.search-link').click();
    await input(page).fill('alpha');
    await expect(tracks(page)).toHaveCount(2);
    const overflow = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    expect(overflow).toBeLessThanOrEqual(0);
    if (process.env.SEARCH_SHOTS_DIR) {
      await page.screenshot({ path: `${process.env.SEARCH_SHOTS_DIR}/search-${device.replace(/ /g, '-')}.png` });
    }
  });
}

test('answers every key quickly in a library of 6,000 tracks', async ({ page }) => {
  await open(page, { nml: largeNml(6000), driveFiles: largeDriveFiles(6000), driveFolders: LARGE_FOLDERS });
  await input(page).fill('track 1');
  await expect(tracks(page)).toHaveCount(20);

  // As a slow tablet would do it.
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
  const times = await page.evaluate(async () => {
    const box = document.querySelector<HTMLInputElement>('.search-input')!;
    const root = document.querySelector('.search-page')!;
    const all: { query: string; ms: number }[] = [];
    // The last two only match as typos, the slowest search there is.
    for (const text of ['artist 12 track', 'label 7 bpm:125', 'cafe key:8a', 'trakc 1234', 'aritst 55']) {
      box.value = '';
      box.dispatchEvent(new Event('input', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 60));
      for (let i = 1; i <= text.length; i++) {
        box.value = text.slice(0, i);
        const start = performance.now();
        const changed = new Promise<boolean>((resolve) => {
          const watch = new MutationObserver(() => { watch.disconnect(); resolve(true); });
          watch.observe(root, { childList: true, subtree: true, characterData: true, attributes: true });
          setTimeout(() => { watch.disconnect(); resolve(false); }, 400);
        });
        box.dispatchEvent(new Event('input', { bubbles: true }));
        // A key that changes no result draws nothing to wait for.
        if (await changed) {
          root.getBoundingClientRect(); // with the layout
          all.push({ query: box.value, ms: performance.now() - start });
        }
      }
    }
    return all;
  });
  const sorted = times.map((t) => t.ms).sort((a, b) => a - b);
  const at = (p: number) => sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))];
  const slowest = times.reduce((a, b) => (a.ms > b.ms ? a : b));
  console.log(`search at 6,000 tracks, CPU slowed 4x: ${times.length} keys, median ${at(0.5).toFixed(0)} ms, `
    + `p95 ${at(0.95).toFixed(0)} ms, slowest ${slowest.ms.toFixed(0)} ms ("${slowest.query}")`);
  expect(times.length).toBeGreaterThan(20);
  // Room for a busy CI machine; the PR has the measured times.
  expect(at(0.5)).toBeLessThan(250);
});
