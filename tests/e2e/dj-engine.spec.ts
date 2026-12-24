import { test, expect, type Page, type Route } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { mockDrive, noPrefetch, seedToken } from './drive-mock';

/**
 * The DJ engine path (ADR 20261220-83 §4), on with localStorage
 * 'player:engine' = 'on': Drive tracks decode in a worker (the Rust decoder in
 * WASM, over range requests to the stream proxy) and play through an
 * AudioWorklet running the Rust engine. Hand-overs are planned by the engine,
 * so their gap is measured in output frames, not in milliseconds of events.
 */

const PSYTECH = '0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a';
const GIG = '0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f66';

const here = dirname(fileURLToPath(import.meta.url));
const playButtons = (page: Page) => page.locator('#playlist-table tbody .play-button');
const title = (page: Page) => page.locator('.player-title');

type Transition = { from: string; to: string; kind: string; gapMs: number };
type EngineState = {
  backend: string;
  parked: boolean;
  running: string | null;
  current: { fileId: string; position: number; id: number } | null;
  loaded: { id: number; fileId: string }[];
  transitions: Transition[];
  opens: { fileId: string; ms: number; requests: number }[];
};
const engine = (page: Page) =>
  page.evaluate(async () => (await import('/player.js')).engineState() as EngineState);

async function engineOn(page: Page) {
  await page.addInitScript(() => localStorage.setItem('player:engine', 'on'));
}

test('a Drive track plays through the engine, and the next follows on the very next frame', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 4 });
  await seedToken(page);
  await engineOn(page);
  await page.addInitScript(() => localStorage.setItem('player:continuous-play', '1'));
  await page.goto(`/playlist/${PSYTECH}`);
  const firstId = (await playButtons(page).nth(0).getAttribute('data-drive-file-id'))!;
  const nextId = (await playButtons(page).nth(1).getAttribute('data-drive-file-id'))!;
  await playButtons(page).first().click();

  await expect.poll(async () => (await engine(page)).backend).toBe('engine');
  await expect.poll(async () => (await engine(page)).running).toBe('running');
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  expect((await engine(page)).current?.fileId).toBe(firstId);
  // No media element plays; the waveform draws without one and follows the engine.
  expect(await page.evaluate(async () => (await import('/player.js')).element())).toBeNull();
  await expect(page.locator('.waveform')).toHaveAttribute('data-waveform-state', 'ready');

  await expect.poll(async () => (await engine(page)).transitions.length, { timeout: 15_000 }).toBeGreaterThan(0);
  const [t] = (await engine(page)).transitions;
  expect(t).toMatchObject({ from: firstId, to: nextId, kind: 'gapless' });
  expect(t.gapMs).toBe(0);
  // The app moved on to the track the engine already plays, without loading it again.
  await expect(page.locator(`.play-button[data-drive-file-id="${nextId}"]`).first()).toHaveClass(/playing/);
  await expect.poll(async () => (await engine(page)).current?.fileId).toBe(nextId);
  // The track that ended is gone: left behind, it would pass for one still queued.
  expect((await engine(page)).loaded.map((l) => l.fileId)).not.toContain(firstId);
  const gaps = await page.evaluate(async () => (await import('/player.js')).gaps());
  expect(gaps[0]).toMatchObject({ from: firstId, to: nextId, gapMs: 0, engine: true });
  await expect(page.locator('.error-banner')).toHaveCount(0);
});

test('gig preview beat-matches into the next track at its load cue', async ({ page }) => {
  // Gig Exit at 136 BPM with a grid, so Gas Chamber (140 BPM, 2.9% away) is within the ±8% a beat-match allows.
  const nml = readFileSync(join(here, 'fixtures', 'collection.nml'), 'utf8').replace(
    /(<ENTRY[^>]*TITLE="Gig Exit"[\s\S]*?)<TEMPO BPM="120.000000"><\/TEMPO>/,
    '$1<TEMPO BPM="136.000000"></TEMPO><CUE_V2 NAME="AutoGrid" DISPL_ORDER="0" TYPE="4" START="100.0" LEN="0.0" REPEATS="-1" HOTCUE="-1"></CUE_V2>',
  );
  expect(nml).toContain('BPM="136.000000"');
  await mockDrive(page, { nml });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${GIG}`);
  await page.locator('#playlist-table tbody tr', { hasText: 'Gig Exit' }).first().locator('.play-button').click();
  await expect(title(page)).toContainText('Gig Exit');
  await page.locator('[data-preview-set]').click();
  await expect(page.locator('[data-preview-range]')).toHaveAttribute('data-end', '31.5');
  await expect.poll(async () => (await engine(page)).backend).toBe('engine');
  // Gas Chamber is queued in the engine once the preview is on.
  await expect.poll(async () => (await engine(page)).opens.some((o) => o.fileId === 'drive-gig-gas-chamber'))
    .toBe(true);

  // 16 beats at 136 BPM is a 7 s fade ending on the last beat before 31.5 s: start a little before it.
  await page.evaluate(async () => (await import('/player.js')).seek(20));
  await expect.poll(async () => (await engine(page)).transitions.find((t) => t.to === 'drive-gig-gas-chamber'),
    { timeout: 20_000 }).toBeTruthy();
  const t = (await engine(page)).transitions.find((x) => x.to === 'drive-gig-gas-chamber')!;
  expect(t).toMatchObject({ from: 'drive-gig-exit', kind: 'beatmatched' });
  await expect(title(page)).toContainText('Gas Chamber');
  // It came in at the load cue (120 s), on a beat of Gas Chamber's grid at or after it.
  const pos = (await engine(page)).current!;
  expect(pos.fileId).toBe('drive-gig-gas-chamber');
  expect(pos.position).toBeGreaterThanOrEqual(120);
  expect(pos.position).toBeLessThan(135);
  // The app took the deck that fades in. Loading the file again would cut the fade off after its first moment.
  const opened = (s: EngineState) => s.opens.filter((o) => o.fileId === 'drive-gig-gas-chamber').length;
  await expect.poll(async () => (await engine(page)).loaded.map((l) => l.fileId), { timeout: 15_000 })
    .not.toContain('drive-gig-exit');
  const after = await engine(page);
  expect(opened(after)).toBe(1);
  expect(after.current!.id).toBe(pos.id);
  // The outgoing track played its whole fade: about 7 s have gone by since it started.
  expect(after.current!.position).toBeGreaterThan(126);
  await expect(page.locator('.error-banner')).toHaveCount(0);
});

test('a track that streams moves to its downloaded copy mid-play, and then needs no network', async ({ page }) => {
  // 240 s: seeking 200 s ahead lands far past the engine's read-ahead (512 KB is 33 s of this file).
  const calls = await mockDrive(page, { wavSeconds: 240 });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  const id = (await playButtons(page).first().getAttribute('data-drive-file-id'))!;
  let release!: () => void;
  const held = new Promise<void>((r) => { release = r; });
  await page.route((u) => u.hostname === 'www.googleapis.com' && u.pathname === `/drive/v3/files/${id}`,
    async (route) => { await held; return route.fallback(); });
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  const source = () => page.evaluate(async () => (await import('/player.js')).bufferState().source as string);
  expect(await source()).toBe('stream');
  const before = await engine(page);

  release();
  await expect.poll(source).toBe('cache');
  await expect(page.locator('.player-buffer')).toHaveAttribute('data-buffer-state', 'cached');

  // The tunnel: nothing reaches the proxy any more.
  const proxied = () => calls.filter((c) => c.kind === 'media' && c.url.includes('/api/proxy/')).length;
  await page.route((u) => u.pathname.startsWith('/api/proxy/'), (route) => route.abort('internetdisconnected'));
  const reads = proxied();
  await page.evaluate(async () => (await import('/player.js')).seek(200));
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(201);
  const after = await engine(page);
  expect(after.current!.id).toBe(before.current!.id); // the same deck and decoder, not a new load
  expect(after.opens.filter((o) => o.fileId === id).length).toBe(1);
  expect(proxied()).toBe(reads);
  await expect(page.locator('[data-network-status]')).toHaveCount(0);
  await expect(page.locator('.error-banner')).toHaveCount(0);
});

test('a track stuck reconnecting reads on once its download completes', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 240 });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  const id = (await playButtons(page).first().getAttribute('data-drive-file-id'))!;
  let release!: () => void;
  const held = new Promise<void>((r) => { release = r; });
  await page.route((u) => u.hostname === 'www.googleapis.com' && u.pathname === `/drive/v3/files/${id}`,
    async (route) => { await held; return route.fallback(); });
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await page.route((u) => u.pathname.startsWith('/api/proxy/'), (route) => route.abort('internetdisconnected'));
  await page.evaluate(async () => (await import('/player.js')).seek(200));
  await expect(page.locator('[data-network-status]')).toHaveAttribute('data-network-status', 'reconnecting');

  release();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(201);
  await expect(page.locator('[data-network-status]')).toHaveCount(0);
});

test('a track opened without a network plays through the engine the next time', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 30 });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await expect(playButtons(page).first()).toBeVisible();
  const offline = (u: URL) => u.hostname === 'www.googleapis.com' || u.pathname.startsWith('/api/proxy/');
  const abort = (route: Route) => route.abort('internetdisconnected');
  await page.route(offline, abort);
  await playButtons(page).first().click();
  // <audio> waits for the network to return.
  await expect(page.locator('[data-network-status]')).toHaveAttribute('data-network-status', 'reconnecting');
  expect((await engine(page)).backend).toBe('audio');
  await page.unroute(offline, abort);

  await playButtons(page).nth(1).click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await playButtons(page).first().click();
  const id = await playButtons(page).first().getAttribute('data-drive-file-id');
  await expect.poll(async () => (await engine(page)).current?.fileId).toBe(id);
  expect((await engine(page)).backend).toBe('engine');
});

test('turning Continuous off mid-track stops at the end instead of handing over', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 6 });
  await seedToken(page);
  await engineOn(page);
  await page.addInitScript(() => localStorage.setItem('player:continuous-play', '1'));
  await page.goto(`/playlist/${PSYTECH}`);
  const firstId = (await playButtons(page).nth(0).getAttribute('data-drive-file-id'))!;
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).loaded.length).toBe(2);
  await page.locator('[data-continuous-play]').uncheck();
  await expect.poll(async () => (await engine(page)).loaded.map((l) => l.fileId)).toEqual([firstId]);
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play', { timeout: 15_000 });
  expect((await engine(page)).transitions).toEqual([]);
});

test('a queued track replaced and asked for again is queued again', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 30 });
  await seedToken(page);
  await engineOn(page);
  await page.addInitScript(() => localStorage.setItem('player:continuous-play', '1'));
  await page.goto(`/playlist/${PSYTECH}`);
  const [a, b, c] = await Promise.all([0, 1, 2].map((i) => playButtons(page).nth(i).getAttribute('data-drive-file-id')));
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).loaded.map((l) => l.fileId)).toEqual([a, b]);
  const next = (id: string) => page.evaluate(async ([cur, n]) => {
    const p = await import('/player.js');
    p.plan({ id: cur }, { id: n, url: `/api/proxy/drive/${n}`, start: 0, auto: true });
  }, [a!, id]);
  await next(c!);
  await expect.poll(async () => (await engine(page)).loaded.map((l) => l.fileId)).toEqual([a, c]);
  await next(b!);
  await expect.poll(async () => (await engine(page)).loaded.map((l) => l.fileId)).toEqual([a, b]);
});

/** Captures the page's AudioContext, and lets a test hide the page: Chromium itself never suspends a hidden page's audio. */
async function hideable(page: Page) {
  await page.addInitScript(() => {
    const w = window as any;
    const Real = window.AudioContext;
    w.AudioContext = class extends Real { constructor(o?: AudioContextOptions) { super(o); w.__ctx = this; } };
    let hidden = false;
    Object.defineProperty(document, 'hidden', { get: () => hidden });
    w.__hide = (on: boolean) => { hidden = on; document.dispatchEvent(new Event('visibilitychange')); };
  });
}
const position = (page: Page) => page.evaluate(async () => (await import('/player.js')).position()!.current as number);

test('a hidden page whose audio is suspended plays on through <audio>, and the engine takes over again', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 60 });
  await seedToken(page);
  await engineOn(page);
  await hideable(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await page.evaluate(async () => (await import('/player.js')).seek(20));
  await expect.poll(() => position(page)).toBeGreaterThan(20.3);

  // Hidden alone changes nothing: a desktop browser plays on.
  await page.evaluate(() => (window as any).__hide(true));
  await page.waitForTimeout(300);
  expect((await engine(page)).backend).toBe('engine');

  // Suspended as well, as mobile Safari does.
  await page.evaluate(() => (window as any).__ctx.suspend());
  await expect.poll(async () => (await engine(page)).backend).toBe('audio');
  await expect.poll(() => position(page)).toBeGreaterThan(20.8);
  expect(await position(page)).toBeLessThan(26);
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Pause');

  const left = await position(page);
  await page.evaluate(() => (window as any).__hide(false));
  await expect.poll(async () => (await engine(page)).backend).toBe('engine');
  await expect.poll(() => position(page)).toBeGreaterThan(left + 0.5);
  expect(await position(page)).toBeLessThan(left + 6);
  expect(await engine(page)).toMatchObject({ parked: false, running: 'running' });
  await expect(page.locator('.error-banner')).toHaveCount(0);
});

test('the engine takes the track back when the audio wakes late', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 60 });
  await seedToken(page);
  await engineOn(page);
  await hideable(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await page.evaluate(() => {
    const w = window as any;
    w.__hide(true);
    // Firefox takes about two seconds to start a suspended context again.
    const resume = w.__ctx.resume.bind(w.__ctx);
    w.__ctx.resume = () => new Promise<void>((done) => setTimeout(() => resume().then(done), 2_000));
    return w.__ctx.suspend();
  });
  await expect.poll(async () => (await engine(page)).backend).toBe('audio');
  await page.evaluate(() => (window as any).__hide(false));
  await expect.poll(async () => (await engine(page)).backend, { timeout: 8_000 }).toBe('engine');
  const at = await position(page);
  await expect.poll(() => position(page)).toBeGreaterThan(at + 0.5);
});

test('tracks go on in the background, one after the other', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 5 });
  await seedToken(page);
  await engineOn(page);
  await hideable(page);
  await page.addInitScript(() => localStorage.setItem('player:continuous-play', '1'));
  await page.goto(`/playlist/${PSYTECH}`);
  const nextId = (await playButtons(page).nth(1).getAttribute('data-drive-file-id'))!;
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await page.evaluate(() => { (window as any).__hide(true); return (window as any).__ctx.suspend(); });
  await expect.poll(async () => (await engine(page)).backend).toBe('audio');
  await expect(page.locator(`.play-button[data-drive-file-id="${nextId}"]`).first()).toHaveClass(/playing/, { timeout: 15_000 });
  expect((await engine(page)).backend).toBe('audio');
  await page.evaluate(() => (window as any).__hide(false));
  await expect.poll(async () => (await engine(page)).current?.fileId).toBe(nextId);
});

test('a play the browser refuses without a click is reported, not shown as playing', async ({ page }) => {
  await mockDrive(page);
  await seedToken(page);
  await engineOn(page);
  await page.addInitScript(() => {
    const play = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      return (window as any).__refuse
        ? Promise.reject(new DOMException('play() needs a user gesture', 'NotAllowedError')) : play.call(this);
    };
  });
  await page.goto(`/playlist/${PSYTECH}`);
  await page.evaluate(() => { (window as any).__refuse = true; });
  await playButtons(page).first().click();
  await expect(page.locator('.error-banner')).toContainText('Playback blocked by the browser');
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  await page.evaluate(() => { (window as any).__refuse = false; });
  await page.locator('.player-toggle').click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
});

test('a pause while the track still opens holds it there', async ({ page }) => {
  let release!: () => void;
  const mediaGate = new Promise<void>((r) => { release = r; });
  await mockDrive(page, { mediaGate });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).backend).toBe('engine');
  await page.evaluate(async () => (await import('/player.js')).pause());
  release();
  await expect.poll(async () => (await engine(page)).loaded.length).toBeGreaterThan(0);
  await expect.poll(async () => (await engine(page)).current).not.toBeNull();
  await page.waitForTimeout(500);
  expect((await engine(page)).current!.position).toBeLessThan(0.05);
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
});

test('the position is remembered across a reload, and play goes on from there', async ({ page }) => {
  await mockDrive(page, { wavSeconds: 60 });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  const id = (await playButtons(page).first().getAttribute('data-drive-file-id'))!;
  const saved = () => page.evaluate(() => JSON.parse(localStorage.getItem('playback:v1') ?? 'null'));
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await page.evaluate(async () => (await import('/player.js')).seek(20));
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(20.5);

  // Still playing: leaving the page saves where it was, not the last 5 s step.
  await page.reload();
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  const left = await saved();
  expect(left).toMatchObject({ fileId: id, duration: 60 });
  expect(left.position).toBeGreaterThan(20.4);
  expect(left.position).toBeLessThan(40);

  await page.locator('.player-toggle').click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(left.position + 0.2);
  await page.locator('.player-toggle').click();
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');
  // A pause saves at once.
  await expect.poll(async () => (await saved()).position).toBeGreaterThan(left.position + 0.2);
});

/** Reloads on a track left at 20 s, whose file is not answered until `release`. */
async function rememberedButNotOpen(page: Page, answer: (route: Route) => Promise<void> = (route) => route.fallback()) {
  await mockDrive(page, { wavSeconds: 60 });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await page.evaluate(async () => (await import('/player.js')).seek(20));
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(20.1);
  await page.locator('.player-toggle').click();
  await expect(page.locator('.player-toggle')).toHaveAttribute('aria-label', 'Play');

  let release!: () => void;
  const gate = new Promise<void>((r) => { release = r; });
  let asked!: () => void;
  const opening = new Promise<void>((r) => { asked = r; });
  await page.route((u) => u.pathname.startsWith('/api/proxy/drive/'), async (route) => {
    asked();
    await gate;
    await answer(route);
  });
  await page.reload();
  await opening;
  await expect.poll(async () => (await engine(page)).backend).toBe('engine');
  return release;
}

test('play pressed while the remembered track still opens is not lost', async ({ page }) => {
  const release = await rememberedButNotOpen(page);
  await page.locator('.player-toggle').click();
  release();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0, { timeout: 8_000 }).toBeGreaterThan(20.8);
  expect((await engine(page)).current!.position).toBeLessThan(30);
});

async function playedToItsEnd(page: Page) {
  await mockDrive(page, { wavSeconds: 3 });
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  await expect(page.locator('.player-toggle')).not.toHaveClass(/playing/, { timeout: 10_000 });
}

test('play after a track has ended starts it again', async ({ page }) => {
  await playedToItsEnd(page);
  await page.locator('.player-toggle').click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0, { timeout: 8_000 }).toBeGreaterThan(0.3);
  // And it ends again: a player that only says it plays never does.
  await expect(page.locator('.player-toggle')).not.toHaveClass(/playing/, { timeout: 10_000 });
});

test('a seek after a track has ended is where play starts it', async ({ page }) => {
  await playedToItsEnd(page);
  await page.evaluate(async () => (await import('/player.js')).seek(2));
  await page.locator('.player-toggle').click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0, { timeout: 8_000, intervals: [50] }).toBeGreaterThan(2);
});

test('a seek while the track still opens is where it starts', async ({ page }) => {
  const release = await rememberedButNotOpen(page);
  await page.evaluate(async () => (await import('/player.js')).seek(40));
  release();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0, { timeout: 8_000 }).toBeCloseTo(40, 0);
  await page.locator('.player-toggle').click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0, { timeout: 8_000 }).toBeGreaterThan(40.3);
});

test('a track refused while it opens is renewed for once, and opens at its place after a sign-in', async ({ page }) => {
  let valid = false;
  // Every renewal gives a token that is refused as well.
  await page.addInitScript(() => {
    (window as any).__renewals = 0;
    Object.defineProperty(window, 'authRefreshToken', {
      get: () => async () => { (window as any).__renewals += 1; return 'still-refused'; },
      set: () => {},
    });
  });
  const release = await rememberedButNotOpen(page, (route) =>
    valid ? route.fallback() : route.fulfill({ status: 401, body: '' }));
  release();
  const renewals = () => page.evaluate(() => (window as any).__renewals as number);
  await expect.poll(renewals).toBeGreaterThan(0);
  await page.waitForTimeout(1_000);
  const settled = await renewals();
  await page.waitForTimeout(1_500);
  expect(await renewals()).toBe(settled);

  valid = true;
  expect(await page.evaluate(async () => (await import('/player.js')).resume())).toBe(true);
  await expect.poll(async () => (await engine(page)).current?.position ?? 0, { timeout: 8_000 }).toBeGreaterThan(20.4);
  expect((await engine(page)).current!.position).toBeLessThan(30);
});

test('a long track renews its sign-in silently every time it expires, not only the first', async ({ page }) => {
  let refused = false;
  await page.exposeFunction('__renewed', () => { refused = false; });
  await page.addInitScript(() => {
    (window as any).__renewals = 0;
    Object.defineProperty(window, 'authRefreshToken', {
      get: () => async () => { (window as any).__renewals += 1; await (window as any).__renewed(); return 'renewed'; },
      set: () => {},
    });
  });
  // Not downloaded, so every seek reads through the proxy.
  await noPrefetch(page);
  await mockDrive(page, { wavSeconds: 300 });
  await page.route((u) => u.pathname.startsWith('/api/proxy/drive/'), (route) =>
    refused ? route.fulfill({ status: 401, body: '' }) : route.fallback());
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).current?.position ?? 0).toBeGreaterThan(0.3);
  for (const at of [100, 200]) {
    const before = await page.evaluate(() => (window as any).__renewals as number);
    refused = true;
    await page.evaluate(async (s) => (await import('/player.js')).seek(s), at);
    await expect.poll(async () => (await engine(page)).current?.position ?? 0, { timeout: 10_000 }).toBeGreaterThan(at + 0.3);
    expect(await page.evaluate(() => (window as any).__renewals as number)).toBeGreaterThan(before);
    await expect(page.locator('[data-player-signin-button]')).toHaveCount(0);
  }
});

test('turning the engine off sends the next load back to <audio>', async ({ page }) => {
  await mockDrive(page);
  await seedToken(page);
  await engineOn(page);
  await page.goto(`/playlist/${PSYTECH}`);
  await playButtons(page).first().click();
  await expect.poll(async () => (await engine(page)).backend).toBe('engine');
  // Turning the engine off sends the next load back to the element.
  await page.evaluate(() => localStorage.setItem('player:engine', 'off'));
  await playButtons(page).nth(1).click();
  await expect.poll(async () => (await engine(page)).backend).toBe('audio');
  await expect.poll(() => page.evaluate(async () => {
    const a = (await import('/player.js')).element();
    return a?.currentTime ?? 0;
  })).toBeGreaterThan(0.3);
});

const MAC = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit';
const IOS = 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko)';
const SAFARI = `${MAC}/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15`;
const IPHONE = `${IOS} Version/26.0 Mobile/15E148 Safari/604.1`;

for (const [device, userAgent, choice, expected] of [
  ['Chrome on a Mac', `${MAC}/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36`, null, 'engine'],
  ['Chrome on Android', 'Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Mobile Safari/537.36', null, 'engine'],
  ['Firefox', 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:153.0) Gecko/20100101 Firefox/153.0', null, 'engine'],
  ['Safari on a Mac or an iPad', SAFARI, null, 'audio'],
  ['an iPhone', IPHONE, null, 'audio'],
  ['Chrome on an iPhone', `${IOS} CriOS/151.0.0.0 Mobile/15E148 Safari/604.1`, null, 'audio'],
  ['Firefox on an iPhone', `${IOS} FxiOS/153.0 Mobile/15E148 Safari/605.1.15`, null, 'audio'],
  ['Safari set to on', SAFARI, 'on', 'engine'],
  ['Chrome set to off', `${MAC}/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36`, 'off', 'audio'],
] as const) {
  test(`${device} plays through ${expected === 'engine' ? 'the engine' : '<audio>'}`, async ({ browser }) => {
    const context = await browser.newContext({ userAgent });
    const page = await context.newPage();
    if (choice) await page.addInitScript((value) => localStorage.setItem('player:engine', value), choice);
    await mockDrive(page);
    await seedToken(page);
    await page.goto(`/playlist/${PSYTECH}`);
    await playButtons(page).first().click();
    await expect.poll(async () => page.evaluate(async () => (await import('/player.js')).position().current)).toBeGreaterThan(0.3);
    expect((await engine(page)).backend).toBe(expected);
    await context.close();
  });
}
