/**
 * Captures the web app's main screens at the CSS viewports of the three target
 * devices (docs/specs/ux-devices.md): the web app in a browser there, not the
 * Android app, which has its own UI (crates/app/src/android). Not an assertion
 * suite: run it with
 *   npx playwright test device-screenshots
 * and look at tests/e2e/screenshots/devices/ (or DEVICE_SHOTS_DIR). THEME=traktor
 * (or neon, night, daylight) captures in that colour scheme.
 */
import { test, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import { mockDrive, seedToken } from './drive-mock';
import { mockDiscover, discoverNml } from './discover-mock';
import { mockCrates, CRATE_ID } from './crates-mock';
import { mockCastSdk } from './cast-mock';

const OUT = process.env.DEVICE_SHOTS_DIR ?? 'screenshots/devices';
const PSYTECH = '0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a';
const SETS = '0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f62';
const THEME = process.env.THEME;

// CSS viewports, measured or derived from the panel and Android density:
// the Bravia renders 1920x1080 at density 320 (2.0); the Tab S11 is 2560x1600
// at 2.0; the S26 is 1080x2340 at about 2.81.
const DEVICES = {
  tv: { viewport: { width: 960, height: 540 }, deviceScaleFactor: 2, isMobile: false, hasTouch: false },
  'tablet-landscape': { viewport: { width: 1280, height: 800 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true },
  'tablet-portrait': { viewport: { width: 800, height: 1280 }, deviceScaleFactor: 2, isMobile: true, hasTouch: true },
  phone: { viewport: { width: 384, height: 832 }, deviceScaleFactor: 2.8125, isMobile: true, hasTouch: true },
} as const;

test.beforeAll(() => mkdirSync(OUT, { recursive: true }));

async function playlist(page: Page, uuid = PSYTECH) {
  await mockDrive(page);
  await seedToken(page);
  await page.goto(`/playlist/${uuid}`);
  await page.locator('#playlist-table tbody tr').first().waitFor();
}

for (const [device, use] of Object.entries(DEVICES)) {
  test.describe(device, () => {
    test.use(use);
    test.beforeEach(async ({ page }) => {
      if (THEME) await page.addInitScript((t) => localStorage.setItem('color-scheme:v1', t), THEME);
    });
    const shot = (page: Page, name: string) =>
      page.screenshot({ path: `${OUT}/web-${device}-${name}${THEME ? `-${THEME}` : ''}.png`, animations: 'disabled' });

    test('library', async ({ page }) => {
      await mockDrive(page);
      await seedToken(page);
      await page.goto('/music');
      // The library's names live in the sidebar, which is a hidden drawer below 1000px.
      await page.locator('article.content').waitFor();
      await page.waitForLoadState('networkidle');
      await shot(page, '01-library');
    });

    test('playlist and drawer', async ({ page }) => {
      await playlist(page);
      await shot(page, '02-playlist');
      const toggle = page.locator('[data-sidebar-toggle]');
      if (await toggle.isVisible()) {
        await toggle.click();
        await page.locator('#app-sidebar').waitFor({ state: 'visible' });
        await shot(page, '03-drawer');
      }
    });

    test('playing with a waveform', async ({ page }) => {
      await playlist(page, SETS);
      await page.locator('#playlist-table tbody tr', { hasText: 'C4 2026-08-16' }).first().locator('.play-button').click();
      await page.locator('.waveform-canvas').waitFor();
      await page.locator('.waveform-status').waitFor({ state: 'detached', timeout: 60_000 });
      await shot(page, '04-playing');
      await page.locator('.expander').first().click();
      await page.locator('.set-tracklist').waitFor();
      await shot(page, '05-set-expanded');
    });

    test('keyboard focus', async ({ page }) => {
      await playlist(page);
      for (let i = 0; i < 6; i++) await page.keyboard.press('Tab');
      await shot(page, '06-focus');
    });

    test('discover', async ({ page }) => {
      await mockDrive(page, { nml: discoverNml() });
      await mockDiscover(page);
      await seedToken(page);
      await page.goto('/discover/H/seeds');
      await page.locator('.discover-title').waitFor();
      await shot(page, '07-discover');
    });

    test('crate', async ({ page }) => {
      await mockDrive(page, { nml: discoverNml() });
      await mockDiscover(page, { realStarter: true });
      await mockCrates(page);
      await seedToken(page);
      await page.goto(`/discover/P/list/${CRATE_ID}`);
      await page.locator('[data-crate-item]').first().waitFor();
      await shot(page, '08-crate');
    });

    test('casting', async ({ page }) => {
      await mockCastSdk(page);
      await playlist(page);
      await page.locator('.cast-button[data-cast-state="ready"]').waitFor();
      await page.locator('.cast-button').click();
      await page.locator('[data-cast-bar]').waitFor();
      await page.locator('.play-button').nth(1).click();
      await page.locator('tr.currently-playing').waitFor();
      await shot(page, '09-casting');
    });
  });
}
