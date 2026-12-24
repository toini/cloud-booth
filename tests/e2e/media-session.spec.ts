import { test, expect, type Page } from '@playwright/test';
import { mockDrive, seedToken } from './drive-mock';

/**
 * Media keys, headset buttons and the lock screen (Media Session), through the
 * <audio> path and the DJ engine alike. The page's handlers are captured and
 * called as the browser would: a test cannot press a hardware key.
 */

const PSYTECH = '0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a';
const playButtons = (page: Page) => page.locator('#playlist-table tbody .play-button');

async function captureSession(page: Page) {
  await page.addInitScript(() => {
    const w = window as any;
    w.__media = { handlers: {}, position: null };
    // On the prototype: WebKit does not keep a patch on the instance.
    const s = MediaSession.prototype as any;
    const set = s.setActionHandler;
    s.setActionHandler = function (action: any, handler: any) { w.__media.handlers[action] = handler; return set.call(this, action, handler); };
    const pos = s.setPositionState;
    s.setPositionState = function (p: any) { w.__media.position = p; return pos.call(this, p); };
  });
}
const press = (page: Page, action: string, details = {}) =>
  page.evaluate(([a, d]) => (window as any).__media.handlers[a as string]({ action: a, ...(d as object) }), [action, details] as const);
const session = (page: Page) => page.evaluate(() => ({
  title: navigator.mediaSession.metadata?.title ?? null,
  artist: navigator.mediaSession.metadata?.artist ?? null,
  state: navigator.mediaSession.playbackState,
  bound: Object.entries((window as any).__media.handlers).filter(([, h]) => h).map(([a]) => a).sort(),
  position: (window as any).__media.position,
}));
const position = (page: Page) => page.evaluate(async () => (await import('/player.js')).position()!.current as number);

for (const engine of ['off', 'on']) {
  test(`media keys show and control what plays (engine ${engine})`, async ({ page }) => {
    await mockDrive(page, { wavSeconds: 60 });
    await seedToken(page);
    await captureSession(page);
    await page.addInitScript((e) => localStorage.setItem('player:engine', e), engine);
    await page.goto(`/playlist/${PSYTECH}`);
    const row = page.locator('#playlist-table tbody tr').filter({ has: page.locator('.play-button') });
    await expect(row.nth(1)).toBeVisible(); // allTextContents() does not wait
    const names = await Promise.all([0, 1].map((i) => row.nth(i).locator('td').allTextContents()));
    await playButtons(page).first().click();

    await expect.poll(async () => (await session(page)).state).toBe('playing');
    const first = await session(page);
    expect(names[0].map((t) => t.trim())).toEqual(expect.arrayContaining([first.title, first.artist]));
    expect(first.bound).toEqual(['nexttrack', 'pause', 'play', 'previoustrack', 'seekto']);
    // A playing media element is what gives a page the media keys; the engine alone would not get them.
    await expect.poll(() => position(page)).toBeGreaterThan(0.3);

    await press(page, 'pause');
    await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
    await expect.poll(async () => (await session(page)).state).toBe('paused');
    await press(page, 'seekto', { seekTime: 30 });
    await press(page, 'play');
    await expect.poll(() => position(page)).toBeGreaterThan(30.3);
    await expect.poll(async () => (await session(page)).position).toMatchObject({ duration: 60 });
    expect((await session(page)).position.position).toBeGreaterThanOrEqual(30);

    await press(page, 'nexttrack');
    await expect.poll(async () => (await session(page)).title).not.toBe(first.title);
    expect(names[1].map((t) => t.trim())).toContain((await session(page)).title);
    await press(page, 'previoustrack');
    await expect.poll(async () => (await session(page)).title).toBe(first.title);
    await expect(page.locator('.error-banner')).toHaveCount(0);
  });
}

test('the track of the last visit shows with its artist before any playlist is open', async ({ page }) => {
  await mockDrive(page);
  await seedToken(page);
  await captureSession(page);
  await page.addInitScript(() => localStorage.setItem('playback:v1', JSON.stringify({
    v: 1, fileId: 'drive-beta', title: 'Beta Pulse', artist: 'Remembered Artist', isWav: true, duration: 2, position: 1, savedAt: Date.now(),
  })));
  await page.goto('/music');
  await expect(page.locator('.player-title')).toContainText('Beta Pulse');
  await expect.poll(() => session(page)).toMatchObject({ title: 'Beta Pulse', artist: 'Remembered Artist', state: 'paused' });
});
