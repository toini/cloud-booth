import type { Page } from '@playwright/test';
import { approvePairing, askForCode, drive, expect, expectAudible, google, openPlaylist, play, test as base } from './fixtures';

/** A paired device's session: Google's access token lives an hour, a set is longer. Here it lives 70 s. */

const TOKEN_S = 70;
const sleep = (seconds: number) => new Promise((r) => setTimeout(r, seconds * 1000));

const test = base.extend<{ paired: Page }>({
  /** Signed in with a code, and Alpha Drift plays. The app renews its token a minute before the end. */
  paired: async ({ device }, use) => {
    await google.tokensLive(TOKEN_S);
    const { page, code } = await askForCode(device);
    await approvePairing(code);
    await expect(page.locator('.folder-tree .tree-label').first()).toBeAttached({ timeout: 40_000 });
    await openPlaylist(page, 'Psytech 2024');
    await play(page, 'Alpha Drift');
    await expectAudible(device);
    await use(page);
  },
});

test('when the token runs out, the music goes on and the next track plays with a renewed one', async ({ paired: page, device }) => {
  test.setTimeout(240_000);
  const before = await google.refreshes();
  const old = await drive.tokenInUse();
  await google.renewWith(1 - old);
  await google.tokensLive(3600);
  await sleep(TOKEN_S);
  await drive.expireToken(old);
  await expectAudible(device);
  await play(page, 'Gamma Echo');
  await expectAudible(device);
  await play(page, 'Alpha Drift'); // its stream address was made with the old token
  await expectAudible(device);
  expect(await google.refreshes(), 'renewed').toBeGreaterThan(before);
});

test('a revoked session asks to sign in again', async ({ paired: page }) => {
  test.fail(true, 'The app only says "Playback failed"');
  await google.revokeAll();
  await sleep(TOKEN_S - 55); // the app has to renew by now
  await play(page, 'Gamma Echo');
  await expect(page.locator('.login-card')).toBeVisible();
});
