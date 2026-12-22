import { request } from '@playwright/test';
import { drive, expect, expectAudible, openPlaylist, play, SIGN_IN, test } from './fixtures';

/** Signing in as people do: the app shows a code, a signed-in browser approves it (ADR 20261220-52). */

test('an approved code leaves the code screen and opens the collection', async ({ device }) => {
  // A real collection takes a while; the app once stayed on the code screen until it was there.
  await drive.delayCollection(15_000);
  const page = await device.launch();
  await page.locator('.dev-sign-in summary').click();
  await page.getByLabel('Server URL').fill(SIGN_IN.server);
  await page.getByLabel(/^Drive API base/).fill(SIGN_IN.drive);
  await page.getByRole('button', { name: 'Pair with this server' }).click();
  const code = (await page.locator('.pair-code').textContent())!.trim();
  expect(code).toMatch(/^[A-Z2-9]{4}-[A-Z2-9]{4}$/);
  await expect(page.locator('.pairing svg.qr')).toBeVisible();

  // The browser: signed in with the code flow, then the approve page's form.
  const origin = `http://localhost:${process.env.ANDROID_E2E_SERVER_PORT}`;
  const browser = await request.newContext({ baseURL: origin, extraHTTPHeaders: { Origin: origin } });
  const signedIn = await browser.post('/api/auth/code', {
    headers: { 'X-Requested-With': 'XMLHttpRequest' },
    data: { code: 'code-toni' },
  });
  expect(signedIn.status()).toBe(200);
  const approved = await browser.post('/api/auth/pair/approve', { form: { code } });
  expect(await approved.text()).toContain('Paired');
  await browser.dispose();

  await expect(page.locator('.login-card'), 'leaves the code screen at the next poll').toBeHidden({ timeout: 8_000 });
  await expect(page.getByText('Loading your collection…')).toBeVisible();
  await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached({ timeout: 60_000 });
  await openPlaylist(page, 'Psytech 2024');
  // The device session gives a token that plays.
  await play(page, 'Alpha Drift');
  await expectAudible(device);
});
