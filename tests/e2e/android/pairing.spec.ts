import { approvePairing, drive, expect, expectAudible, openPlaylist, play, SIGN_IN, test } from './fixtures';

/** Signing in as people do: the app shows a code, a signed-in browser approves it (ADR 20261220-52). */

test('an approved code leaves the code screen and opens the collection', async ({ device }) => {
  // A real collection takes a while; the app once stayed on the code screen until it was there.
  await drive.delayCollection(15_000);
  const page = await device.launch();
  await page.locator('.dev-sign-in summary').click();
  // Pressed first: a TV gives the focus back when no key or press moved it.
  for (const [field, value] of [[page.getByLabel('Server URL'), SIGN_IN.server], [page.getByLabel(/^Drive API base/), SIGN_IN.drive]] as const) {
    await field.click();
    await field.fill(value);
  }
  await page.getByRole('button', { name: 'Pair with this server' }).click();
  const code = (await page.locator('.pair-code').textContent())!.trim();
  expect(code).toMatch(/^[A-Z2-9]{4}-[A-Z2-9]{4}$/);
  await expect(page.locator('.pairing svg.qr')).toBeVisible();

  await approvePairing(code);

  await expect(page.locator('.login-card'), 'leaves the code screen at the next poll').toBeHidden({ timeout: 8_000 });
  await expect(page.getByText('Loading your collection…')).toBeVisible();
  await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached({ timeout: 60_000 });
  await openPlaylist(page, 'Psytech 2024');
  // The device session gives a token that plays.
  await play(page, 'Alpha Drift');
  await expectAudible(device);
});
