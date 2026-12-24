import { test, expect } from '@playwright/test';
import { mockDrive, seedToken } from './drive-mock';

/**
 * The app calls itself Cloud Booth. "Traktor" is Native Instruments' product: it names the collection, never the app.
 */
const PSYTECH = '/playlist/0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a';

test('the sign-in page and its title say Cloud Booth', async ({ page }) => {
  await page.goto('/');
  await expect(page.locator('.login-logo')).toHaveText('CLOUD BOOTH');
  await expect(page.locator('.login-sub')).toHaveText('Google Drive');
  await expect(page).toHaveTitle('Sign in · Cloud Booth');
});

test('every page title ends in the app name', async ({ page }) => {
  await mockDrive(page);
  await seedToken(page);
  await page.goto('/music');
  await expect(page).toHaveTitle('Collection · Cloud Booth');
  await page.goto(PSYTECH);
  await expect(page).toHaveTitle('Psytech 2024 · Cloud Booth');
  for (const path of ['/search', '/discover/H', '/spotify', '/spotify/liked']) {
    await page.goto(path);
    await expect(page, path).toHaveTitle(/^(?!Collection|Psytech).+ · Cloud Booth$/);
  }
});

for (const [device, width, height] of [
  ['phone', 384, 780], ['small phone', 360, 740], ['tablet upright', 800, 1224], ['tablet on its side', 1280, 744], ['TV', 960, 540],
] as const) {
  test(`the name fits the header and the drawer: ${device}`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await mockDrive(page);
    await seedToken(page);
    await page.goto(PSYTECH);
    await expect(page.locator('#playlist-table tbody tr')).toHaveCount(4);
    if (device === 'TV') {
      await page.addStyleTag({ path: '../../crates/app/src/android/shared.css' });
      await page.evaluate(() => document.body.classList.add('cb-shared', 'tv'));
    }

    // One line, on the screen (the drawer slides in), not cut short, and clear of the buttons to its right.
    const fits = (selector: string) => page.locator(selector).evaluate((el) => {
      const range = document.createRange();
      range.selectNodeContents(el);
      const text = range.getBoundingClientRect();
      const clip = [...function* () { for (let p: Element | null = el; p; p = p.parentElement) yield p; }()]
        .filter((p) => getComputedStyle(p).overflowX !== 'visible').map((p) => p.getBoundingClientRect().right);
      const next = [...el.closest('.sidebar, .top-row')!.querySelectorAll('.search-link, .remote-toggle, .sidebar-close')]
        .map((b) => b.getBoundingClientRect()).filter((b) => b.width > 0 && b.left > text.left && b.top < text.bottom && b.bottom > text.top);
      return {
        lines: new Set([...range.getClientRects()].map((r) => Math.round(r.top))).size,
        clipped: text.left < 0 || Math.min(innerWidth, ...clip) < text.right - 1,
        overlaps: next.some((b) => b.left < text.right - 1),
      };
    });
    const ok = { lines: 1, clipped: false, overlaps: false };
    const top = page.locator('.top-brand-logo');
    if (await top.isVisible()) {
      await expect(top).toHaveText('CLOUD BOOTH');
      expect(await fits('.top-brand-logo')).toEqual(ok);
      await page.locator('.sidebar-toggle').click();
    }
    await expect(page.locator('.traktor-logo h4')).toHaveText('CLOUD BOOTH');
    // The drawer has finished sliding in.
    await expect.poll(() => page.locator('.sidebar').evaluate((el) => el.getBoundingClientRect().left)).toBe(0);
    await expect.poll(() => fits('.traktor-logo h4')).toEqual(ok);
  });
}
