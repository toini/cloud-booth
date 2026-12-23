import { test, expect } from '@playwright/test';
import { mockDrive, noPrefetch, seedToken } from './drive-mock';

/** Without a Spotify client on the server, nothing of Spotify shows (ADR 20261222-46). */
test('a server without a Spotify client shows no Spotify section', async ({ page }) => {
  await noPrefetch(page);
  await mockDrive(page);
  await seedToken(page);
  const config = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/spotify/config');
  await page.goto('/spotify');
  expect(await (await config).json()).toEqual({ available: false });
  await expect(page.locator('#app-sidebar').getByText('My Sets')).toBeVisible();
  await expect(page.getByText('Spotify is not set up for this app')).toBeVisible();
  await expect(page.locator('[data-spotify-nav]')).toHaveCount(0);
});
