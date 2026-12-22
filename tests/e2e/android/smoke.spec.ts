import { expect, expectAudible, expectSilent, openPlaylist, SIGN_IN, test } from './fixtures';

/** The first things anyone does with the app: sign in, open a playlist, play it. */

test('signing in on the login card opens the collection', async ({ device }) => {
  const page = await device.launch();
  await expect(page.locator('.login-card')).toBeVisible();

  await page.locator('.dev-sign-in summary').click();
  for (const [label, value] of [['Server URL', SIGN_IN.server], ['Access token', SIGN_IN.token], ['Drive API base', SIGN_IN.drive]]) {
    const field = page.getByLabel(label);
    await field.click(); // on a TV the app moves the focus back when no key or tap moved it
    await field.fill(value);
    await expect(field).toHaveValue(value);
  }
  await page.locator('.dev-buttons').getByRole('button', { name: 'Sign in', exact: true }).click();

  await expect(page.locator('.login-card')).toBeHidden();
  await openPlaylist(page, 'Psytech 2024');
  await expect(page.locator('tbody tr')).toHaveCount(4);
});

test('a playlist track plays: sound comes out and the system shows it', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await app.locator('tbody tr').first().getByRole('button').click();

  await expect(app.locator('.player-title')).toContainText('Alpha Drift');
  await expectAudible(device);
  expect((await device.session())?.title).toBe('Alpha Drift');
  // The page's own clock follows the service.
  await expect(app.locator('.player-time')).not.toContainText('0:00');
});

test('pause silences it, and play carries on from the same place', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await app.locator('tbody tr').first().getByRole('button').click();
  await expectAudible(device);

  await app.locator('.player-toggle').click();
  await expectSilent(device);
  const paused = (await device.session())!.positionMs;
  expect(paused).toBeGreaterThan(1000);

  await app.locator('.player-toggle').click();
  await expectAudible(device);
  expect((await device.session())!.positionMs).toBeGreaterThan(paused);
});

test('signing out stops the music and returns to the login card', async ({ app, device }) => {
  await openPlaylist(app, 'Psytech 2024');
  await app.locator('tbody tr').first().getByRole('button').click();
  await expectAudible(device);

  await app.getByRole('button', { name: 'Sign out' }).click();
  await expect(app.locator('.login-card')).toBeVisible();
  await expect.poll(() => device.output()).toBeNull();
});
