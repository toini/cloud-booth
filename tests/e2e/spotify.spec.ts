import { test, expect, type Browser, type Page } from '@playwright/test';
import { mockDrive, noPrefetch, seedToken } from './drive-mock';
import { FAKE_FIRESTORE_PORT, FAKE_SPOTIFY_PORT, PORT } from './playwright.spotify.config';

/**
 * Spotify playlists and liked tracks beside the collection (ADR 20261222-46), against the real server with
 * Spotify and the connection store faked (fake-spotify.mjs, fake-firestore.mjs).
 */

type Call = { path: string; grant?: string; offset?: string | null; scope?: string; dialog?: string };
const control = async (path: string) => {
  const r = await fetch(`http://localhost:${FAKE_SPOTIFY_PORT}/__control/${path}`, { method: 'POST' });
  return ((await r.json()) as { calls: Call[] }).calls;
};

/** What the server stored, by document name. */
const store = async (path: string) => {
  const r = await fetch(`http://localhost:${FAKE_FIRESTORE_PORT}/__control/${path}`, { method: 'POST' });
  return ((await r.json()) as { documents: Record<string, Record<string, unknown>> }).documents;
};

const nav = (page: Page) => page.locator('[data-spotify-nav]');
const rows = (page: Page) => page.locator('[data-spotify-row]');

async function open(page: Page, path = '/music', token?: string) {
  await noPrefetch(page);
  await mockDrive(page);
  await seedToken(page, token);
  await page.goto(path);
  await expect(nav(page).locator('a').first()).toBeAttached();
}

/** Clicks through to the fake Spotify in its own tab and answers there. */
async function signIn(page: Page, answer: 'Agree' | 'Cancel' = 'Agree') {
  await page.getByRole('button', { name: 'Accept and connect' }).click();
  const popup = page.waitForEvent('popup');
  await page.getByRole('link', { name: 'Continue to Spotify' }).click();
  const tab = await popup;
  await tab.getByRole('link', { name: answer }).click();
  await expect(tab.getByRole('heading')).toHaveText(answer === 'Agree' ? 'Connected' : 'Not connected');
  await tab.close();
}

async function connect(page: Page) {
  await open(page);
  await nav(page).getByRole('link', { name: 'Connect Spotify' }).click();
  await signIn(page);
  await expect(nav(page).getByRole('link', { name: 'Fake warm-up' })).toBeVisible();
}

/** Another browser: it shares nothing with the first but the Google account whose token it has. */
async function elsewhere(browser: Browser, token?: string): Promise<Page> {
  const page = await (await browser.newContext()).newPage();
  await open(page, '/music', token);
  return page;
}

test.beforeEach(async () => {
  await control('reset');
  await store('reset');
});

test('nothing of Spotify is asked or listed until an account is connected', async ({ page }) => {
  await open(page);
  await expect(page.locator('#app-sidebar').getByText('My Sets')).toBeVisible();
  await expect(nav(page).getByRole('link')).toHaveText(['Connect Spotify']);
  expect(await control('state')).toEqual([]);
});

test('connecting lists the playlists, and the connection survives a reload', async ({ page, context }) => {
  await connect(page);
  await expect(nav(page).getByRole('link')).toHaveText([
    'Liked tracks', 'Fake warm-up', 'Fake long list', 'Fake empty list', 'Fake editorial list', 'Spotify connection']);
  const calls = await control('state');
  expect(calls[0]).toEqual({ path: '/authorize', scope: 'playlist-read-private user-library-read', dialog: 'true' });

  expect((await context.cookies()).map((c) => c.name)).not.toContain('tgd_spotify');

  await page.reload();
  await expect(nav(page).getByRole('link', { name: 'Fake warm-up' })).toBeVisible();
});

test('connected in one browser, another one shows it without a Spotify sign-in, and another account does not', async ({ page, browser }) => {
  await connect(page);
  const second = await elsewhere(browser);
  await expect(nav(second).getByRole('link', { name: 'Fake warm-up' })).toBeVisible();
  await nav(second).getByRole('link', { name: 'Fake warm-up' }).click();
  await expect(rows(second)).toHaveCount(6);
  expect((await control('state')).filter((c) => c.path === '/authorize')).toHaveLength(1);

  const robin = await elsewhere(browser, 'other-user-token');
  await expect(nav(robin).getByRole('link')).toHaveText(['Connect Spotify']);

  const kept = JSON.stringify(await store('state'));
  expect(kept).toContain('p2.');
  expect(kept).not.toMatch(/toni|rt-\d|at-\d|Fake warm-up|warmup1|Made-up song/);
});

test('disconnecting in one browser reaches the other', async ({ page, browser }) => {
  await connect(page);
  const second = await elsewhere(browser);
  const third = await elsewhere(browser);
  for (const p of [second, third]) await expect(nav(p).getByRole('link', { name: 'Fake warm-up' })).toBeVisible();
  await nav(page).getByRole('link', { name: 'Spotify connection' }).click();
  await expect(page.getByText('This ends the connection on all your browsers and devices.')).toBeVisible();
  await page.getByRole('button', { name: 'Disconnect Spotify' }).click();
  await expect(nav(page).getByRole('link')).toHaveText(['Connect Spotify']);
  // On the next list it asks for, and on the connection page.
  await nav(second).getByRole('link', { name: 'Liked tracks' }).click();
  await nav(third).getByRole('link', { name: 'Spotify connection' }).click();
  for (const p of [second, third]) {
    await expect(p.getByRole('heading', { name: 'Connect Spotify' })).toBeVisible();
    await expect(nav(p).getByRole('link')).toHaveText(['Connect Spotify']);
  }
  expect(JSON.stringify(await store('state'))).not.toContain('p2.');
});

test('a browser left on the connection page sees what another one connected when it opens the page again', async ({ page, browser }) => {
  await open(page, '/spotify');
  await expect(page.getByRole('heading', { name: 'Connect Spotify' })).toBeVisible();
  await connect(await elsewhere(browser));
  await page.locator('#app-sidebar a[href="/music"]').first().click();
  await nav(page).getByRole('link', { name: 'Connect Spotify' }).click();
  await expect(page.getByRole('heading', { name: 'Spotify is connected' })).toBeVisible();
  await expect(nav(page).getByRole('link', { name: 'Fake warm-up' })).toBeVisible();
});

test('when the store does not answer the page says so, and does not offer to connect', async ({ page }) => {
  await connect(page);
  await store('down?on=1');
  await page.goto('/spotify');
  await expect(page.locator('.spotify-problem')).toContainText('could not look up your Spotify connection');
  await expect(page.getByRole('button', { name: 'Accept and connect' })).toHaveCount(0);
  await store('down?on=0');
  await page.getByRole('button', { name: 'Try again' }).click();
  await expect(page.getByRole('heading', { name: 'Spotify is connected' })).toBeVisible();
});

test('a playlist shows its tracks, says what cannot be opened, and links to Spotify', async ({ page }) => {
  await connect(page);
  await nav(page).getByRole('link', { name: 'Fake warm-up' }).click();
  await expect(page.locator('.spotify-heading h1')).toHaveText('Fake warm-up');
  await expect(rows(page)).toHaveCount(6);
  await expect(page.locator('.spotify-page .spotify-logo img')).toBeVisible();
  await expect(page.getByText('These tracks play in Spotify.')).toBeVisible();

  const play = rows(page).nth(0).getByRole('link');
  await expect(play).toHaveText('PLAY ON SPOTIFY');
  await expect(play).toHaveAttribute('href', 'https://open.spotify.com/track/song1');
  await expect(play).toHaveAttribute('target', '_blank');
  await expect(rows(page).nth(2)).toContainText('A local file in Spotify');
  await expect(rows(page).nth(2).getByRole('link')).toHaveCount(0);
  await expect(rows(page).nth(3)).toContainText('Not available in your country');
  await expect(rows(page).nth(4)).toContainText('No longer on Spotify');
  await expect(rows(page).nth(5)).toContainText('Podcast episode');
  await expect(page.getByRole('link', { name: 'OPEN SPOTIFY' }))
    .toHaveAttribute('href', 'https://open.spotify.com/playlist/warmup1');
  // Nothing here is a play button of ours.
  await expect(page.locator('.spotify-page').getByRole('button')).toHaveCount(0);
});

test('a playlist id is in no request to this server, so in no log', async ({ page }) => {
  const seen: string[] = [];
  page.on('request', async (r) => {
    if (new URL(r.url()).port === String(PORT)) seen.push(r.url(), (await r.allHeaders()).referer ?? '');
  });
  await connect(page);
  await nav(page).getByRole('link', { name: 'Fake warm-up' }).click();
  await expect(rows(page)).toHaveCount(6);
  await expect(page).toHaveURL(/\/spotify\/playlist#warmup1$/);
  await expect(nav(page).locator('a.active')).toHaveText(['Fake warm-up']);
  await page.reload();
  await expect(rows(page)).toHaveCount(6);
  await nav(page).getByRole('link', { name: 'Fake empty list' }).click();
  await expect(page.getByText('This list is empty')).toBeVisible();
  await page.goBack();
  await expect(rows(page)).toHaveCount(6);
  expect(seen.some((u) => u.includes('/api/spotify/playlist?'))).toBe(true);
  expect(seen.filter((u) => /warmup1|empty1/.test(u))).toEqual([]);
});

test('a long list loads on request, liked tracks have their page', async ({ page }) => {
  await connect(page);
  await nav(page).getByRole('link', { name: 'Fake long list' }).click();
  await expect(rows(page)).toHaveCount(100);
  await expect(page.locator('.spotify-heading')).toContainText('100 of 130 tracks');
  await page.getByRole('button', { name: 'Load more' }).click();
  await expect(rows(page)).toHaveCount(130);
  await expect(page.getByRole('button', { name: 'Load more' })).toHaveCount(0);

  await nav(page).getByRole('link', { name: 'Liked tracks' }).click();
  await expect(rows(page)).toHaveCount(3);
  // A list that is already here is not asked for again, nor paged on.
  await nav(page).getByRole('link', { name: 'Fake long list' }).click();
  await expect(rows(page)).toHaveCount(130);
  await nav(page).getByRole('link', { name: 'Fake empty list' }).click();
  await expect(page.getByText('This list is empty')).toBeVisible();
});

test('Spotify saying no is shown, and is asked again only on request', async ({ page }) => {
  await connect(page);
  await nav(page).getByRole('link', { name: 'Fake editorial list' }).click();
  await expect(page.locator('.spotify-problem')).toContainText('Open it in Spotify');

  await control('fail?path=/v1/me/tracks&status=429&reason=QUOTA_EXCEEDED');
  await nav(page).getByRole('link', { name: 'Liked tracks' }).click();
  await expect(page.locator('.spotify-problem')).toContainText('quota');
  await page.waitForTimeout(1500);
  expect((await control('heal')).filter((c) => c.path === '/v1/me/tracks')).toHaveLength(1);
  await page.getByRole('button', { name: 'Try again' }).click();
  await expect(rows(page)).toHaveCount(3);
});

test('declining at Spotify says so and offers to try again', async ({ page }) => {
  await open(page, '/spotify');
  await signIn(page, 'Cancel');
  await expect(page.locator('.spotify-problem')).toContainText('declined');
  await signIn(page);
  await expect(page.getByRole('heading', { name: 'Spotify is connected' })).toBeVisible();
});

test('an ended connection asks to reconnect', async ({ page }) => {
  await connect(page);
  await control('revoke-all');
  await nav(page).getByRole('link', { name: 'Fake warm-up' }).click();
  await expect(page.getByRole('heading', { name: 'Spotify needs to be connected again' })).toBeVisible();
  await expect(nav(page).getByRole('link')).toHaveText(['Reconnect Spotify']);
});

/** Everything this origin keeps in the browser, as text. */
const everythingStored = (page: Page) => page.evaluate(async () => {
  const done = <T,>(r: IDBRequest<T>) => new Promise<T>((ok, no) => {
    r.onsuccess = () => ok(r.result);
    r.onerror = () => no(r.error);
  });
  const text = (v: unknown) => (v instanceof ArrayBuffer || ArrayBuffer.isView(v)
    ? new TextDecoder().decode(v as ArrayBuffer) : JSON.stringify(v));
  const out = [JSON.stringify(localStorage), JSON.stringify(sessionStorage)];
  for (const { name } of await indexedDB.databases()) {
    const db = await done(indexedDB.open(name!));
    for (const store of db.objectStoreNames) {
      const keys = await done(db.transaction(store).objectStore(store).getAllKeys());
      const values = await done(db.transaction(store).objectStore(store).getAll());
      out.push(...[...keys, ...values].map(text));
    }
    db.close();
  }
  return out.join('\n');
});

test('nothing Spotify sent is stored, and disconnecting forgets it all', async ({ page }) => {
  await connect(page);
  await nav(page).getByRole('link', { name: 'Fake warm-up' }).click();
  await expect(rows(page)).toHaveCount(6);
  const stored = await everythingStored(page);
  // The check sees what the app does keep.
  expect(stored).toContain('fixture-access-token');
  expect(stored).not.toMatch(/Fake warm-up|Made-up song|p[12]\./);

  await nav(page).getByRole('link', { name: 'Spotify connection' }).click();
  await page.getByRole('button', { name: 'Disconnect Spotify' }).click();
  await expect(nav(page).getByRole('link')).toHaveText(['Connect Spotify']);
  await page.goBack();
  await expect(page.getByRole('heading', { name: 'Connect Spotify' })).toBeVisible();
  await expect(rows(page)).toHaveCount(0);
});

test('signing out of Cloud Booth leaves Spotify connected for the account', async ({ page, browser }) => {
  await connect(page);
  await page.getByRole('button', { name: 'Sign out' }).click();
  await expect(page).toHaveURL(/\/login/);
  const second = await elsewhere(browser);
  await expect(nav(second).getByRole('link', { name: 'Fake warm-up' })).toBeVisible();
});

test.describe('phone', () => {
  test.use({ viewport: { width: 384, height: 650 }, isMobile: true, hasTouch: true });

  test('a list fits the screen', async ({ page }) => {
    await open(page, '/spotify');
    await signIn(page);
    await expect(page.getByRole('heading', { name: 'Spotify is connected' })).toBeVisible();
    await page.locator('[data-sidebar-toggle]').click();
    await nav(page).getByRole('link', { name: 'Fake warm-up' }).click();
    await expect(rows(page).nth(0).getByRole('link')).toBeInViewport();
    expect(await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth))
      .toBeLessThanOrEqual(0);
  });
});
