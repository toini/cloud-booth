import type { Page } from '@playwright/test';
import { approvePairing, askForCode, drive, expect, expectAudible, google, openPlaylist, play, test as base } from './fixtures';

/** A paired device's session: Google's access token lives an hour, a set is longer. Here it lives 70 s. */

const TOKEN_S = 70;

const test = base.extend<{ paired: { page: Page; until: number } }>({
  /** Signed in with a code, and Alpha Drift plays; `until` is when the token runs out. The app renews it a minute before. */
  paired: async ({ device }, use) => {
    await google.tokensLive(TOKEN_S);
    const { page, code } = await askForCode(device);
    await approvePairing(code);
    await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached({ timeout: 40_000 });
    const until = Date.now() + TOKEN_S * 1000;
    await openPlaylist(page, 'Psytech 2024');
    await play(page, 'Alpha Drift');
    await expectAudible(device);
    await use({ page, until });
  },
});

const sleepUntil = (at: number) => new Promise((r) => setTimeout(r, Math.max(0, at - Date.now())));

test('when the token runs out, the music goes on and the next track plays with a renewed one', async ({ paired, device }) => {
  const { page, until } = paired;
  const before = await google.refreshes();
  await google.tokensLive(3600); // the renewed one
  await sleepUntil(until);
  await drive.expireToken();
  await expectAudible(device);
  await play(page, 'Gamma Echo');
  await expectAudible(device);
  await play(page, 'Alpha Drift'); // its stream address was made with the old token
  await expectAudible(device);
  expect(await google.refreshes(), 'renewed').toBeGreaterThan(before);
});

test('a revoked session asks to sign in again', async ({ paired }) => {
  test.fail(true, 'The app only says "Playback failed"');
  const { page, until } = paired;
  await google.revokeAll();
  await sleepUntil(until - 55_000); // the app has to renew by now
  await play(page, 'Gamma Echo');
  await expect(page.locator('.login-card')).toBeVisible();
});
