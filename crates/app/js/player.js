// One audio element plays for the whole app. Two tracks playing at once used
// to be possible because every AudioTrack owned its own Audio(); with a single
// active element it is unrepresentable.
//
// A second, hidden element holds the next track loaded and decoded at its start
// point ("primed"), so advancing swaps elements and plays at once instead of
// loading a new source. Only the active element's events count: the spare's are
// ignored until it becomes the active one, and it never plays while spare.

import * as cache from './prefetch.js';
import * as dj from './dj/engine.js';

let audio = null;   // the active element
let spare = null;   // the other one: empty, or primed with the next track
let dotnet = null;
let currentId = null;

// Gig preview (ADR 20261018-47 §4). Checked here on every timeupdate (~4 Hz)
// rather than in .NET, whose progress callback is throttled to whole seconds.
let endAt = null;      // seconds; null = play to the natural end
let pendingStart = null; // seek once metadata is known

// Token expiry. The proxy URL carries no token: auth.js keeps the current one
// in a cookie, so every range slice is fetched with a fresh token. A 401 can
// still happen (a renewal the browser blocked, a revoked grant); then the
// element errors at the slice it could not fetch, and this reloads the same
// URL at the same position once a renewed token is in the cookie.
let currentUrl = null;
let wantPlaying = false;   // the user's intent, which an error does not change
let retriedAuth = false;   // one silent renewal per failure, not a loop
let stalled = null;        // { at, wasPlaying } while waiting for a sign-in

// Every new source is a new load. Skipping quickly through tracks supersedes
// loads before they finish, and whatever a superseded load still raises (its
// play() rejecting, an error event, the pause the switch causes) is about a
// track nobody is waiting for any more. It used to surface as "Playback
// failed", count as a dead track in gig preview, and auto-advance.
let generation = 0;
let switching = false; // a playing element is being given a new source

// Where the element's bytes come from. 'stream' is the proxy URL, fetched in
// slices as it plays; 'cache' is the whole file, downloaded by prefetch.js,
// which needs no network at all. A track starts streaming and moves to the
// cache, at the same position, once its download completes.
let source = 'stream';
let swapping = false;           // moving the loaded track from stream to cache
const cacheFailed = new Set();  // files whose cached copy would not play: stream them

// A network drop while streaming. The element gives up on a failed slice (or
// waits on one forever); this reloads at the same position, with backoff, until
// it plays again or the download finishes and takes over.
let reconnect = null;           // { attempt, at, timer, unsupported }
let waitingSince = null;        // the element has been starved of data since
let waitTimer = null;
const SHOW_BUFFERING_MS = 1_500;
const STALL_RELOAD_MS = 15_000;
const MAX_RECONNECT_MS = 15_000;
const MAX_UNSUPPORTED = 3;
let net = '';                   // '' | 'buffering' | 'reconnecting'
let nextId = null;              // the planned next track, for the "ready offline" sign

function load(url) {
    generation++;
    switching = !audio.paused;
    audio.src = url;
}

const report = (state) => dotnet?.invokeMethodAsync('OnPlaybackStateChanged', state, currentId);

// timeupdate fires ~4x/second; that is already a lot of interop, so only push
// when the whole second changes.
let lastWholeSecond = -1;
const reportProgress = (force) => {
    if (!audio) return;
    const engine = backend === 'engine';
    const now = engine ? engineTime : audio.currentTime;
    const t = Math.floor(now);
    if (!force && t === lastWholeSecond) return;
    lastWholeSecond = t;
    dotnet?.invokeMethodAsync('OnProgress', now, engine ? engineDuration : audio.duration || 0);
};

export function init(dotNetRef) {
    dotnet = dotNetRef;
    audio = wire(new Audio());
    spare = wire(new Audio());
    dj.subscribe(onEngine);
    // Compiled and started ahead, so the first play does not wait for it.
    if (engineEnabled()) dj.start();
    document.addEventListener('visibilitychange', onVisibility);

    cache.subscribe(onCacheChanged);
    addEventListener('online', () => { if (reconnect) fireReconnect(); });
}

/** Gives an element the player's listeners, which act only while it is the active one. */
function wire(el) {
    // Read ahead as far as the browser will; prefetch.js does the rest.
    el.preload = 'auto';
    // While the engine plays, the active element only carries silence (startCarrier).
    const on = (type, fn) => el.addEventListener(type, (e) => { if (el === audio && backend === 'audio') fn(e); });
    el.addEventListener('pause', () => { if (el === audio && backend === 'engine') carrierPaused(); });

    // A swap to the cached copy is the same track at the same place: no spinner.
    on('loadstart', () => { switching = false; if (!swapping) report('loading'); });
    on('loadedmetadata', () => { swapping = false; });
    on('canplay', () => {
        dispatchEvent(new Event('player:canplay'));
        report('ready');
        reportProgress(true);
        if (!wantPlaying) settleNetwork();
    });
    on('waiting', () => { if (wantPlaying) startWaiting(); });
    on('timeupdate', () => {
        if (waitingSince != null && !audio.paused && audio.readyState >= 3) settleNetwork();
        if (endAt != null && audio.currentTime >= endAt) {
            endAt = null; // once per track
            markAdvance();
            report('previewEnd');
        }
        reportProgress(false);
        if (engineEnabled()) announceTime(audio.currentTime, false);
        primeIfDue();
    });
    // Seeking past the end is a deliberate "let me hear this bit": the seek wins
    // and the track plays on, rather than jumping straight to the next one.
    on('seeking', () => {
        if (endAt != null && audio.currentTime > endAt) endAt = null;
    });
    on('loadedmetadata', () => {
        if (pendingStart != null) {
            audio.currentTime = pendingStart;
            pendingStart = null;
        }
    });
    on('durationchange', () => reportProgress(true));
    on('seeked', () => { reportProgress(true); settled(); });
    on('playing', () => { settled(); retriedAuth = false; settleNetwork(); markPlaying(); report('playing'); });
    // Switching tracks pauses the old one on the way; that is not the user pausing.
    on('pause', () => { if (!switching) { settled(); report('paused'); } });
    on('ended', () => { settled(0); markAdvance(); report('ended'); });
    on('error', () => { onError(); });
    return el;
}

/* ---------- the primed next track ---------- */

// What to prime (from plan): { id, url, start }. And what is primed in `spare`:
// { id, start, source, ready }. Primed as soon as the next track's download is
// complete; a track that streams is primed PRIME_LEAD_S before this one ends,
// so the spare does not fetch through the proxy any earlier than it must.
let primeTarget = null;
let primed = null;
let plannedCurrent = null;
let startedPrimed = null; // the loaded track came from the primed element (diagnostics)
const PRIME_LEAD_S = 30;

// 'off' turns priming off: every advance loads a new source, as before. For
// measuring the difference, and a manual escape hatch.
function primingEnabled() {
    try { return localStorage.getItem('player:prime') !== 'off'; } catch { return true; }
}

function discardPrimed() {
    if (!primed) return;
    primed = null;
    spare.removeAttribute('src');
    spare.load();
}

/** Primes the next track when it is ready to be (see above), unless it already is. */
function primeIfDue() {
    // The engine queues the next track itself (syncQueue).
    if (backend === 'engine') return;
    const t = primeTarget;
    if (!t || !audio || t.id === currentId || !primingEnabled()) return;
    if (primed?.id === t.id && primed.start === t.start) return;
    // Primed for the track that is about to start: play() takes it.
    if (primed && primed.id === plannedCurrent && primed.id !== currentId) return;
    const local = cacheFailed.has(t.id) ? null : cache.objectUrl(t.id);
    if (!local) {
        // Still downloading, or too big to: stream it, but only near the end.
        const end = endAt ?? audio.duration;
        if (!isFinite(end) || end - audio.currentTime > PRIME_LEAD_S) return;
        const s = cache.status(t.id);
        if (s && s.state !== 'skipped' && s.state !== 'failed' && end - audio.currentTime > 5) return;
    }
    discardPrimed();
    const p = { id: t.id, start: t.start, source: local ? 'cache' : 'stream', ready: false };
    primed = p;
    const ready = () => { if (primed === p) p.ready = true; };
    spare.addEventListener('loadedmetadata', () => {
        if (primed !== p) return;
        if (p.start > 0) {
            spare.addEventListener('seeked', ready, { once: true });
            spare.currentTime = p.start;
        } else {
            if (spare.readyState >= 3) ready();
            else spare.addEventListener('canplay', ready, { once: true });
        }
    }, { once: true });
    spare.addEventListener('error', () => { if (primed === p) discardPrimed(); }, { once: true });
    spare.src = local ?? t.url;
}

/**
 * Makes the primed spare the active element for `fileId`, if it holds exactly
 * that file at `start` and is ready. The old element is emptied. Returns false
 * when the normal load has to happen instead.
 */
function takePrimed(fileId, start) {
    const p = primed;
    if (!p || p.id !== fileId || !p.ready || Math.abs(p.start - start) > 0.25 || spare.error) {
        discardPrimed();
        startedPrimed = null;
        return false;
    }
    primed = null;
    startedPrimed = fileId;
    const old = audio;
    audio = spare;
    spare = old;
    generation++;           // whatever the old element still raises is stale
    switching = false;
    source = p.source;
    old.pause();
    old.removeAttribute('src');
    old.load();
    lastWholeSecond = -1;
    // WaveSurfer follows the element that plays.
    dispatchEvent(new CustomEvent('player:element', { detail: audio }));
    return true;
}

/**
 * Where the loaded track is, for the waveform's cursor and for remember.js: with
 * the engine on, neither has an element to follow. `isSettled` marks a start, a
 * pause, a seek or an end, which are worth remembering at once.
 */
function announceTime(position, isSettled) {
    if (!isSettled) dispatchEvent(new CustomEvent('player:time', { detail: position }));
    const duration = backend === 'engine' ? engineDuration : audio.duration || 0;
    dispatchEvent(new CustomEvent('player:position', { detail: { fileId: currentId, position, duration, settled: isSettled } }));
}

function settled(position) {
    if (engineEnabled()) announceTime(position ?? (backend === 'engine' ? engineTime : audio.currentTime), true);
}

/** Tells the waveform sampler which file is loaded, so it can drop work for another. */
function announceTrack() {
    dispatchEvent(new CustomEvent('player:track', { detail: currentId }));
}

/**
 * Resolves once the loaded track can play (or right away when nothing is
 * loading), so work that competes for the network waits for the audio to start.
 * Rejects with an AbortError when `signal` aborts first.
 */
export function whenPlayable(signal) {
    const file = currentId;
    return new Promise((resolve, reject) => {
        if (!audio || !file || (backend === 'engine' ? !opening : audio.readyState >= 3)) { resolve(); return; }
        if (signal?.aborted) { reject(new DOMException('aborted', 'AbortError')); return; }
        // Events of the page, not of an element: a track can move between elements and the engine as it loads.
        const cleanup = () => {
            removeEventListener('player:canplay', done);
            removeEventListener('player:track', changed);
            signal?.removeEventListener('abort', aborted);
        };
        const done = () => { cleanup(); resolve(); };
        // Another track settles it: the caller re-checks. The same one again is only being reopened.
        const changed = () => { if (currentId !== file) done(); };
        const aborted = () => { cleanup(); reject(new DOMException('aborted', 'AbortError')); };
        addEventListener('player:canplay', done);
        addEventListener('player:track', changed);
        signal?.addEventListener('abort', aborted);
    });
}

/** What is primed, for tests and diagnostics. */
export function primedState() {
    return primed ? { id: primed.id, start: primed.start, source: primed.source, ready: primed.ready } : null;
}

/* ---------- whole-file cache ---------- */

/** The cached copy when there is one (and it has not failed to play), else the stream. */
function sourceFor(fileId, streamUrl) {
    const local = cacheFailed.has(fileId) ? null : cache.objectUrl(fileId);
    source = local ? 'cache' : 'stream';
    return local ?? streamUrl;
}

/**
 * The current and next track to have downloaded, from PlayerService:
 * `{ id, bytes }` each, or null. `bytes` is the NML's estimate, so a set too
 * big for the cache is never started. `next` also carries `url` (its stream)
 * and `start` (0, or its load cue in gig preview), to prime it with.
 */
export function plan(current, next) {
    nextId = next?.id ?? null;
    plannedCurrent = current?.id ?? null;
    for (const t of [current, next]) if (t?.id) gridOf.set(t.id, { bpm: t.bpm ?? null, gridMs: t.gridMs ?? null });
    nextPlan = next?.id && next.url ? next : null;
    if (backend === 'engine') syncQueue();
    // `stream` marks a store stream (Discover): its CDN sends no CORS headers, so
    // it can never be downloaded whole. It is played and primed by src only.
    cache.setPlan([current, next].filter((x) => x && !x.stream).map(({ id, bytes }) => ({ id, bytes })));
    primeTarget = next?.id && next.url ? { id: next.id, url: next.url, start: next.start ?? 0 } : null;
    // PlayerService plans before it plays: the primed track may be the one
    // about to start, which play() then takes.
    const keep = primed && (primed.id === plannedCurrent
        || (primed.id === primeTarget?.id && primed.start === primeTarget?.start));
    if (!keep) discardPrimed();
    primeIfDue();
    reportBuffer(true);
}

/**
 * Moves the loaded track onto its downloaded copy at the same position and in
 * the same play state. After this a dropped connection cannot touch it.
 */
function swapToCache() {
    if (backend === 'engine') { engineUseCache(currentId); return; }
    if (!audio || !currentId || source === 'cache' || stalled || cacheFailed.has(currentId)) return;
    const local = cache.objectUrl(currentId);
    if (!local) return;
    // Mid-seek the position is not settled yet; swap once it is.
    if (audio.seeking) { audio.addEventListener('seeked', swapToCache, { once: true }); return; }

    const at = pendingStart ?? reconnect?.at ?? audio.currentTime;
    const play = wantPlaying;
    clearReconnect();
    swapping = true;
    source = 'cache';
    pendingStart = at > 0 ? at : null;
    load(local);
    const gen = generation;
    if (play) audio.play().catch((e) => playFailed(e, gen));
    reportBuffer(true);
}

function onCacheChanged(id) {
    if (currentId && source === 'stream' && cache.blob(currentId)) swapToCache();
    if (backend === 'engine' && id && id !== currentId) engineUseCache(id);
    if (id && id === primeTarget?.id) primeIfDue();
    reportBuffer(false);
}

/* ---------- buffering and reconnecting ---------- */

function startWaiting() {
    if (waitingSince != null) return;
    waitingSince = performance.now();
    clearTimeout(waitTimer);
    waitTimer = setTimeout(() => {
        if (waitingSince == null) return;
        setNet(reconnect ? 'reconnecting' : 'buffering');
        // A connection that hangs instead of failing never raises an error.
        waitTimer = setTimeout(() => {
            if (waitingSince == null || !wantPlaying || source === 'cache') return;
            scheduleReconnect(audio.currentTime);
        }, STALL_RELOAD_MS - SHOW_BUFFERING_MS);
    }, SHOW_BUFFERING_MS);
}

/** Data is flowing again (or nobody is waiting for it). */
function settleNetwork() {
    waitingSince = null;
    clearTimeout(waitTimer);
    clearReconnect();
    setNet('');
}

function clearReconnect() {
    if (reconnect) clearTimeout(reconnect.timer);
    reconnect = null;
}

/** Reloads the stream at `at` after a backoff; the browser coming online cuts it short. */
function scheduleReconnect(at, unsupported = reconnect?.unsupported ?? 0) {
    const attempt = (reconnect?.attempt ?? 0) + 1;
    if (reconnect) clearTimeout(reconnect.timer);
    const delay = Math.min(MAX_RECONNECT_MS, 500 * 2 ** (attempt - 1));
    reconnect = { attempt, at, unsupported, timer: setTimeout(fireReconnect, delay) };
    setNet('reconnecting');
}

function fireReconnect() {
    const r = reconnect;
    if (!r || !audio || !currentId) return;
    clearTimeout(r.timer);
    // The download may have finished meanwhile: then the network is moot.
    if (cache.blob(currentId) && !cacheFailed.has(currentId)) { swapToCache(); return; }
    // Kept until the element plays (or has data, when paused), so a reload that
    // fails again backs off further. One that hangs is retried regardless.
    reconnect = { ...r, timer: setTimeout(() => { if (reconnect) scheduleReconnect(r.at); }, STALL_RELOAD_MS) };
    reload(r.at, wantPlaying, true);
}

function setNet(value) {
    if (net === value) return;
    net = value;
    reportBuffer(true);
}

let lastBuffer = '';
function reportBuffer(force) {
    if (!dotnet) return;
    const s = currentId ? cache.status(currentId) : null;
    const state = !currentId ? 'none'
        : source === 'cache' ? 'cached'
        : !s || s.state === 'skipped' || s.state === 'failed' ? 'stream'
        : s.state === 'complete' ? 'cached'
        : 'downloading';
    const fraction = state === 'cached' ? 1 : s?.total ? Math.min(1, s.received / s.total) : 0;
    const nextReady = !!nextId && nextId !== currentId && cache.blob(nextId) != null;
    // Two-percent steps are plenty for a progress line, and keep interop quiet.
    const key = `${currentId}|${state}|${Math.floor(fraction * 50)}|${nextReady}|${net}`;
    if (key === lastBuffer && !force) return;
    lastBuffer = key;
    dotnet.invokeMethodAsync('OnBufferChanged', state, fraction, nextReady, net);
}

/** What the cache and the connection look like now, for tests and diagnostics. */
export function bufferState() {
    return { source, net, reconnecting: !!reconnect, cache: cache.debug() };
}

/**
 * What the proxy says about this URL now. A media element never exposes the
 * status of the request that failed: a 401 on a mid-file slice surfaces as
 * MEDIA_ERR_NETWORK, the same as a dropped connection, so ask once.
 */
async function probe(url) {
    try {
        // A Discover preview's URL answers with a redirect to a store's CDN, which
        // fetch() cannot read cross-origin; ?probe=1 makes our server answer the
        // status itself instead (ADR 20261025-54 §2.3).
        if (isStoreStream(url)) {
            const res = await fetch(url + (url.includes('?') ? '&' : '?') + 'probe=1', { cache: 'no-store' });
            return res.status;
        }
        const res = await fetch(url, { method: 'GET', headers: { Range: 'bytes=0-0' }, cache: 'no-store' });
        res.body?.cancel?.();
        return res.status;
    } catch {
        return 0;
    }
}

function isStoreStream(url) {
    return typeof url === 'string' && url.startsWith('/api/proxy/discover/');
}

// A store stream's signed URL can expire under a paused track: our endpoint then
// redirects to a fresh one, so the first failure of a load gets one reload.
let retriedStream = false;

/** Loads the same URL again at `at`. The preview bound (endAt) is left alone. */
function reload(at, play, keepReconnect) {
    if (!audio || !currentUrl || backend === 'engine') return;
    if (!keepReconnect) clearReconnect();
    pendingStart = at > 0 ? at : null;
    wantPlaying = play;
    load(sourceFor(currentId, currentUrl));
    const gen = generation;
    if (play) {
        audio.play().catch((e) => playFailed(e, gen));
    } else {
        audio.addEventListener('loadedmetadata', () => report('paused'), { once: true });
    }
}

async function onError() {
    // A new load resets `error`, so an event left over from a superseded load
    // finds none.
    if (!audio.error) return;
    const gen = generation;
    const id = currentId;
    const url = currentUrl;
    if (!id || !url) { report('error'); return; }

    // Where it stopped, before anything reloads: the position to resume at.
    const at = pendingStart ?? reconnect?.at ?? audio.currentTime;
    const wasPlaying = wantPlaying;
    const code = audio.error.code;

    // The downloaded copy would not play: stream it instead, from here.
    if (source === 'cache') {
        cacheFailed.add(id);
        swapping = false;
        reload(at, wasPlaying);
        return;
    }

    // Also how an undecodable file (MEDIA_ERR_SRC_NOT_SUPPORTED, the same code a
    // 401 body gives) is told apart from an expired token: the proxy says 200.
    const status = await probe(url);
    if (gen !== generation) return; // another load started meanwhile

    // The network, not the file: no answer at all, or a fetch that failed on a
    // file the proxy still serves. Reconnect at the same place, however long
    // the tunnel. (A bad file fails as MEDIA_ERR_SRC_NOT_SUPPORTED instead.)
    if (status === 0 || (code === MediaError.MEDIA_ERR_NETWORK && (status < 400 || status >= 500))) {
        scheduleReconnect(at);
        return;
    }
    // A reload that fails before any data is also MEDIA_ERR_SRC_NOT_SUPPORTED,
    // and the network may be back by the time the proxy is asked. Limited, as a
    // file that really is bad gives the same answer.
    const unsupported = (reconnect?.unsupported ?? 0) + 1;
    if (reconnect && status < 400 && unsupported <= MAX_UNSUPPORTED) {
        scheduleReconnect(at, unsupported);
        return;
    }
    if (status === 200 && isStoreStream(url) && !retriedStream) {
        retriedStream = true;
        reload(at, wasPlaying);
        return;
    }
    if (status !== 401 && status !== 403) {
        // Given up: no reload behind the error's back. Play still finds the position.
        if (reconnect) clearTimeout(reconnect.timer);
        setNet('');
        report('error');
        return;
    }

    if (!retriedAuth) {
        retriedAuth = true;
        const token = await (window.authRefreshToken?.() ?? Promise.resolve(null));
        if (gen !== generation) return;
        if (token) { reload(at, wasPlaying); return; }
    }

    // Could not renew without the user. Hold the position; resume() continues
    // from it after a sign-in.
    stalled = { at, wasPlaying };
    wantPlaying = false;
    dotnet?.invokeMethodAsync('OnProgress', at, audio.duration || 0);
    report('unauthorized');
}

/**
 * Continues after a sign-in, from exactly where a 401 stopped it. Returns
 * false when nothing was stalled, so the caller can fall back to a plain play.
 */
export function resume() {
    if (!stalled) return false;
    if (backend === 'engine') {
        stalled = null;
        retriedAuth = false;
        wantPlaying = true;
        if (opening) { reopen(currentId, currentUrl); return true; } // it never opened
        dj.retry();
        dj.resume();
        startCarrier();
        report('playing');
        return true;
    }
    const { at } = stalled;
    stalled = null;
    retriedAuth = false;
    reload(at, true);
    return true;
}

/**
 * Plays `fileId`. `startAt`/`stopAt` apply when this loads a new file. For the
 * file already loaded they apply only with `rebound`: then `stopAt` replaces the
 * preview bound and a non-null `startAt` seeks. Without it, a resume of the same
 * file keeps its position and its preview bound.
 */
export async function play(fileId, url, startAt, stopAt, rebound) {
    if (!audio) return;
    if (engineEligible(fileId, url) && (currentId !== fileId || backend === 'engine')) {
        return playEngine(fileId, url, startAt, stopAt, rebound);
    }
    leaveEngine();
    if (currentId !== fileId) {
        const primedNow = takePrimed(fileId, startAt > 0 ? startAt : 0);
        pendingStart = primedNow || !(startAt > 0) ? null : startAt;
        endAt = stopAt ?? null;
        currentUrl = url;
        currentId = fileId;
        announceTrack();
        stalled = null;
        retriedAuth = false;
        retriedStream = false;
        swapping = false;
        settleNetwork();
        if (primedNow) reportProgress(true);
        else load(sourceFor(fileId, url));
        reportBuffer(true);
    } else if (stalled) {
        resume();
        return;
    } else if (reconnect || audio.error) {
        // Paused while reconnecting, or a dead stream: continue from where it was.
        if (rebound) endAt = stopAt ?? null;
        const at = rebound && startAt != null ? startAt : reconnect?.at ?? audio.currentTime;
        reload(at, true);
        return;
    } else if (rebound) {
        // The file is already loaded: the bounds were passed on purpose, for gig
        // preview starting on (or resuming) the current track.
        endAt = stopAt ?? null;
        if (startAt != null) {
            // currentTime cannot be set before metadata; a cued track may lack it.
            if (audio.readyState >= 1) { pendingStart = null; audio.currentTime = Math.max(0, startAt); }
            else pendingStart = startAt > 0 ? startAt : null;
        }
    }
    wantPlaying = true;
    const gen = generation;
    try {
        await audio.play();
    } catch (e) {
        playFailed(e, gen);
    }
}

/**
 * Autoplay rejection or a load failure — surface it rather than hanging the
 * button in a permanent "loading" state. A failed load also fires the
 * element's error event, whose handler knows whether it was the token. An
 * AbortError only means a newer load or a pause overtook this play(), e.g. Next
 * clicked while the track was still buffering; and anything raised once another
 * load has started is stale the same way.
 */
function playFailed(e, gen) {
    if (gen !== generation || e?.name === 'AbortError') return;
    if (e?.name === 'NotAllowedError') { report('blocked'); return; }
    if (audio?.error) return;
    report('error');
}

/**
 * Loads a track without playing it, at a saved position. The seek waits for
 * metadata: currentTime cannot be set on a fresh source before it.
 */
export function cue(fileId, url, position) {
    if (!audio) return;
    if (engineEligible(fileId, url)) { cueEngine(fileId, url, position); return; }
    leaveEngine();
    // No preview bound: a restored track plays on to its natural end.
    endAt = null;
    pendingStart = position > 0 ? position : null;
    currentId = fileId;
    announceTrack();
    currentUrl = url;
    stalled = null;
    retriedAuth = false;
    wantPlaying = false;
    swapping = false;
    settleNetwork();
    discardPrimed();
    load(sourceFor(fileId, url));
    reportBuffer(true);
    // Registered after init's listener, so the pending seek has been applied.
    audio.addEventListener('loadedmetadata', () => {
        if (currentId === fileId && audio.paused) report('paused');
    }, { once: true });
}

export function pause() {
    if (backend === 'engine') {
        wantPlaying = false;
        dj.pause();
        audio.pause();
        settled();
        report('paused');
        return;
    }
    wantPlaying = false;
    // A pending reconnect stays, so play continues from its position; the
    // "buffering" sign goes, since nothing is waiting for data any more.
    waitingSince = null;
    clearTimeout(waitTimer);
    if (!reconnect) setNet('');
    audio?.pause();
}

export function stop() {
    if (!audio) return;
    leaveEngine();
    generation++;
    audio.pause();
    audio.removeAttribute('src');
    audio.load();
    currentId = null;
    announceTrack();
    currentUrl = null;
    stalled = null;
    wantPlaying = false;
    endAt = null;
    pendingStart = null;
    swapping = false;
    source = 'stream';
    nextId = null;
    primeTarget = null;
    discardPrimed();
    settleNetwork();
    // Downloads stop; finished files stay, for a quick replay.
    cache.stopAll();
    report('idle');
    reportBuffer(true);
}

/** Arms or clears the preview end for the loaded file. */
export function setBounds(stopAt) {
    endAt = stopAt ?? null;
    if (backend === 'engine' && !opening) dj.setEnd(endAt);
}

export function seek(seconds) {
    if (!audio || !isFinite(seconds)) return;
    if (backend === 'engine') {
        if (endAt != null && seconds > endAt) { endAt = null; if (!opening) dj.setEnd(null); }
        engineSeek(seconds);
        settled();
        reportProgress(true);
        return;
    }
    audio.currentTime = Math.max(0, seconds);
}

/**
 * The one audio element, so WaveSurfer can attach to it instead of loading its
 * own. None when the DJ engine is on: a track can then move between the engine
 * and the element, so the waveform follows the `player:time` events, which both
 * send, and seeks through the app, as it does for Cast.
 */
export function element() {
    return backend === 'engine' || (engineEnabled() && !engineBroken) ? null : audio;
}

export function position() {
    if (backend === 'engine') return { current: engineTime, duration: engineDuration };
    return audio ? { current: audio.currentTime, duration: audio.duration || 0 } : null;
}

export function dispose() {
    stop();
    audio = null;
    spare = null;
    dotnet = null;
}

/* ---------- transition timing (tests and diagnostics) ---------- */

// The gap between one track ending (or reaching its preview end) and the next
// one playing: what a listener hears as silence between tracks.
const transitions = [];
let advanceFrom = null; // { id, at }

function markAdvance() {
    advanceFrom = { id: currentId, at: performance.now() };
}

function markPlaying() {
    if (!advanceFrom || advanceFrom.id === currentId) return;
    transitions.push({
        from: advanceFrom.id, to: currentId, gapMs: performance.now() - advanceFrom.at,
        primed: startedPrimed === currentId, at: audio.currentTime,
    });
    if (transitions.length > 20) transitions.shift();
    advanceFrom = null;
}

/** The last few track-to-track gaps, newest last. */
export function gaps() {
    return transitions.slice();
}

/* ---------- the DJ engine (ADR 20261220-83 §4) ---------- */

// Drive tracks play through the Rust engine (dj/engine.js): sample-exact
// gapless hand-overs, and beat-matched or crossfaded ones in gig preview.
// localStorage 'player:engine' = 'off' keeps them on <audio>, and 'on' forces
// the engine where it is not the default (engineByDefault). Store streams (no CORS) and
// anything the engine cannot open stay on <audio>, with no error shown.
let backend = 'audio';          // what plays the loaded track: 'audio' | 'engine'
let engineTime = 0;             // the engine's position for the loaded track
let engineDuration = 0;
let engineBroken = false;       // the engine failed to start: <audio> from now on
const engineFailed = new Set(); // files the engine could not open
const gridOf = new Map();       // fileId -> { bpm, gridMs }, from plan()
let nextPlan = null;            // plan()'s next track

/**
 * In Chromium's browsers and Firefox. Not in WebKit, which is Safari and every
 * browser on an iPhone or iPad (they call themselves CriOS and FxiOS there):
 * its page froze after a reload in 2 of about 70 test runs with the engine
 * (ADR 83, amendment 2026-12-23).
 */
function engineByDefault() {
    return /(Chrome|Firefox)\//.test(navigator.userAgent);
}

function engineEnabled() {
    let choice = null;
    try { choice = localStorage.getItem('player:engine'); } catch { /* storage blocked: the default */ }
    return choice === 'on' || (choice !== 'off' && engineByDefault());
}

function engineEligible(fileId, url) {
    return !parked && engineEnabled() && !engineBroken && !engineFailed.has(fileId)
        && typeof url === 'string' && url.startsWith('/api/proxy/drive/');
}

/**
 * Starts the engine if it has not been. When it cannot start, the player stays
 * on <audio> from then on and `fallback` replays the request there.
 */
async function engineStarted(fallback) {
    if (await dj.start()) return true;
    engineBroken = true;
    leaveEngine();
    currentId = null;
    fallback();
    return false;
}

/** Hands the player back to <audio>: the engine stops. */
function leaveEngine() {
    if (backend !== 'engine') return;
    backend = 'audio';
    audio.loop = false;
    dj.stop();
    dispatchEvent(new CustomEvent('player:element', { detail: audio }));
}

/* The carrier: while the engine plays, the active element loops silence beside
 * it. A Web Audio graph alone gets no media keys and no lock screen controls,
 * only a playing media element does. It also keeps the element allowed to play,
 * so it can take over in the background (toElement), and its play() tells when
 * the browser refuses to start without a click. */

let silence = null;    // object URL of a silent WAV, 10 s: browsers ignore media keys for shorter media
let blocked = false;   // the browser refused to play without a click

function silentWav() {
    const rate = 8_000;
    const size = rate * 10;
    const v = new DataView(new ArrayBuffer(44 + size));
    const text = (at, s) => { for (let i = 0; i < s.length; i++) v.setUint8(at + i, s.charCodeAt(i)); };
    text(0, 'RIFF'); v.setUint32(4, 36 + size, true); text(8, 'WAVEfmt ');
    v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true);
    v.setUint32(24, rate, true); v.setUint32(28, rate, true); v.setUint16(32, 1, true); v.setUint16(34, 8, true);
    text(36, 'data'); v.setUint32(40, size, true);
    new Uint8Array(v.buffer, 44).fill(128); // 8-bit silence
    return URL.createObjectURL(new Blob([v.buffer], { type: 'audio/wav' }));
}

/* Tempo, key lock and EQ, in the engine. An element that stands in for it has
 * the first two; the browser gives it no EQ. */

let mixer = { tempo: 1, keyLock: true, low: 0, mid: 0, high: 0 }; // the bands in dB

/** `m`: { tempo, keyLock, low, mid, high }. Holds for every track until it is set again. */
export function setMixer(m) {
    mixer = m;
    dj.setMixer(m);
    if (parked) elementTempo(m.tempo);
}

/** The tempo the engine plays at now, or null when the engine is not what plays. */
export function mixerTempo() {
    return backend === 'engine' ? dj.now()?.tempo ?? mixer.tempo : null;
}

function elementTempo(tempo) {
    for (const el of [audio, spare]) {
        el.preservesPitch = mixer.keyLock;
        el.defaultPlaybackRate = tempo; // what a newly loaded source starts at
        el.playbackRate = tempo;
    }
}

/** Loads the carrier into the active element, and plays it when the engine plays. */
function startCarrier() {
    silence ??= silentWav();
    elementTempo(1);
    if (audio.src !== silence) { audio.src = silence; audio.loop = true; }
    if (!wantPlaying) { audio.pause(); return; }
    blocked = false;
    audio.play().catch((e) => {
        if (e?.name !== 'NotAllowedError' || backend !== 'engine' || !wantPlaying) return;
        blocked = true;
        wantPlaying = false;
        dj.pause();
        report('blocked');
    });
}

/** The browser or the system paused the carrier: a phone call, unplugged headphones. */
function carrierPaused() {
    if (wantPlaying && audio.paused) pause();
}

/* In the background. Where the platform suspends Web Audio with the page hidden
 * (mobile Safari), the element takes the track over at the same place, and
 * plays on until the page is visible again. No DJ mixing meanwhile. */

let parked = false; // playing through the element because the page is hidden
let waking = false; // visible again, but the browser has not started the audio yet

function onVisibility() {
    if (!audio) return;
    if (document.hidden) { parkIfSuspended(); return; }
    if (parked) toEngine();
    else if (backend === 'engine' && wantPlaying) dj.wake();
}

function parkIfSuspended() {
    if (backend !== 'engine' || !wantPlaying || !document.hidden || dj.running()) return;
    const at = engineTime;
    parked = true;
    leaveEngine();
    elementTempo(mixer.tempo);
    reload(at, true);
    primeIfDue();
}

/** The page is visible again: the engine takes the track back from the element. */
async function toEngine() {
    parked = false;
    waking = false;
    const id = currentId;
    const url = currentUrl;
    if (backend !== 'audio' || !id || stalled || reconnect || !engineEligible(id, url)) return;
    const gen = generation;
    // Refused (it may need a tap) or slow: the element plays on, and the engine takes over once the audio runs.
    if (wantPlaying && !(await dj.wake())) { waking = true; return; }
    if (gen === generation) {
        try {
            // Held while it opens; the element plays meanwhile.
            await dj.load(id, engineInfo(id, url, audio.currentTime, endAt), () => false);
        } catch { return; }
    }
    if (backend !== 'audio') return; // another track took the engine
    if (gen !== generation) {
        dj.stop();
        if (currentId === id && !document.hidden) toEngine(); // it moved to its downloaded copy meanwhile
        return;
    }
    const at = audio.currentTime;
    const duration = audio.duration || 0;
    generation++;
    backend = 'engine';
    opening = null;
    engineTime = at;
    engineDuration = duration;
    discardPrimed();
    settleNetwork();
    source = engineBlob(id) ? 'cache' : 'stream';
    dj.seek(at);
    startCarrier();
    if (wantPlaying) dj.resume();
    engineUseCache(id);
    syncQueue();
    reportBuffer(true);
}

const engineBlob = (fileId) => (cacheFailed.has(fileId) ? null : cache.blob(fileId));

function engineInfo(fileId, url, start, end) {
    return { url, blob: engineBlob(fileId), start: start > 0 ? start : 0, end: end ?? null, ...(gridOf.get(fileId) ?? {}) };
}

/** Moves what the engine has loaded of `fileId` onto its downloaded copy: a dropped connection cannot touch it then. */
function engineUseCache(fileId) {
    const blob = engineBlob(fileId);
    if (!blob) return;
    dj.useBlob(fileId, blob);
    if (fileId === currentId) { source = 'cache'; reportBuffer(true); }
}

/** Queues plan()'s next track in the engine when the player moves on to it by itself. */
function syncQueue() {
    const n = nextPlan;
    if (n && n.auto && !n.stream && n.id !== currentId && engineEligible(n.id, n.url)) {
        dj.queue(n.id, engineInfo(n.id, n.url, n.start ?? 0, n.end ?? null), !!n.mix)
            .then(() => engineUseCache(n.id), () => {}); // downloaded while it opened
    } else {
        dj.clearQueue();
    }
}

// The place the track is to start from, while the engine opens it: { at, moved }. The engine has nothing
// to seek or bound until then, so what is asked meanwhile is kept here and applied when it opens.
let opening = null;

/** `playing`: whether it is to play, or to be held at `at`. */
function enterEngine(fileId, url, playing, at) {
    opening = { at: at > 0 ? at : 0, moved: false };
    generation++;
    if (backend !== 'engine') discardPrimed();
    backend = 'engine';
    wantPlaying = playing;
    startCarrier();
    currentId = fileId;
    currentUrl = url;
    engineTime = opening.at;
    engineDuration = 0;
    source = engineBlob(fileId) ? 'cache' : 'stream';
    stalled = null;
    retriedAuth = false;
    settleNetwork();
    announceTrack();
}

/* A track that played to its end is gone from the engine: play opens it again, from the top or from where
 * the user has moved it since. Only as long as no other load has started. */
let over = null; // { gen, at }
const isOver = () => over?.gen === generation;

async function playEngine(fileId, url, startAt, stopAt, rebound) {
    const now = dj.now();
    if (currentId !== fileId && now?.fileId === fileId && backend === 'engine') {
        // The engine already moved on to it (a hand-over): take it as it plays.
        opening = null;
        currentId = fileId;
        currentUrl = url;
        endAt = stopAt ?? null;
        source = engineBlob(fileId) ? 'cache' : 'stream';
        stalled = null;
        announceTrack();
        wantPlaying = true;
        lastWholeSecond = -1;
        engineTime = now.position;
        engineDuration = now.duration;
        settled();
        report('playing');
        reportProgress(true);
        reportBuffer(true);
        syncQueue();
        return;
    }
    if (currentId !== fileId) {
        // Before anything awaits, so the waveform mounting meanwhile finds no element to follow.
        enterEngine(fileId, url, true, startAt);
        endAt = stopAt ?? null;
        report('loading');
        reportBuffer(true);
        await openInEngine(fileId, url);
        return;
    }
    if (stalled) { resume(); return; }
    if (isOver()) {
        const at = rebound && startAt != null ? startAt : over.at;
        const end = rebound ? stopAt : endAt;
        currentId = null;
        await play(fileId, url, at, end, false);
        return;
    }
    if (rebound) {
        endAt = stopAt ?? null;
        if (!opening) dj.setEnd(endAt);
        if (startAt != null) engineSeek(startAt);
    }
    wantPlaying = true;
    startCarrier();
    if (opening) { dj.wake(); report('loading'); return; } // it plays once it opens
    dj.resume();
    settled();
    report('playing');
}

function cueEngine(fileId, url, position) {
    enterEngine(fileId, url, false, position);
    endAt = null;
    reportBuffer(true);
    openInEngine(fileId, url);
}

function engineSeek(seconds) {
    const at = Math.max(0, seconds);
    if (opening) { opening.at = at; opening.moved = true; }
    else if (isOver()) over.at = at;
    else dj.seek(at);
    engineTime = at;
}

/** Opens the current track, then plays or holds it, as was last asked for. */
async function openInEngine(fileId, url) {
    const gen = generation;
    if (!(await engineStarted(() => reopen(fileId, url)))) return;
    if (gen !== generation) return;
    try {
        await dj.load(fileId, engineInfo(fileId, url, opening.at, endAt), () => wantPlaying);
    } catch (e) {
        if (gen === generation) engineLoadFailed(fileId, url, e);
        return;
    }
    if (gen !== generation) return;
    const { at, moved } = opening;
    opening = null;
    dispatchEvent(new Event('player:canplay'));
    retriedAuth = false;
    dj.setEnd(endAt);
    if (moved) dj.seek(at);
    engineTime = at;
    settled();
    // Paused, or refused by the browser, while it opened.
    if (!blocked) report(wantPlaying ? 'playing' : 'paused');
    reportProgress(true);
    engineUseCache(fileId); // downloaded while it opened
    syncQueue();
}

/** Loads the track that did not open again, on whichever player takes it now. */
function reopen(fileId, url) {
    const at = opening?.at ?? 0;
    const stopAt = endAt;
    currentId = null;
    if (wantPlaying) { play(fileId, url, at, stopAt, false); return; }
    cue(fileId, url, at);
    endAt = stopAt;
}

/**
 * The engine could not open the file. An expired session is renewed as on
 * <audio>; anything else (a format it does not decode, a dead network) falls
 * back to <audio> for this file, which knows how to report and reconnect.
 */
async function engineLoadFailed(fileId, url, e) {
    if (e?.status === 401 || e?.status === 403) {
        const gen = generation;
        if (!retriedAuth) {
            retriedAuth = true;
            const token = await (window.authRefreshToken?.() ?? Promise.resolve(null));
            if (gen !== generation) return;
            if (token) {
                reopen(fileId, url);
                retriedAuth = true; // a new load clears it, and a token refused again would renew for ever
                return;
            }
        }
        stalled = { at: opening.at, wasPlaying: wantPlaying };
        wantPlaying = false;
        audio.pause();
        report('unauthorized');
        return;
    }
    console.warn('DJ engine could not open', fileId, e?.message ?? e);
    engineFailed.add(fileId);
    leaveEngine();
    reopen(fileId, url);
    // The network's fault, not the file's: only this load goes to <audio>.
    if (!e?.status || e.status >= 500) engineFailed.delete(fileId);
}

function onEngine(ev) {
    if (ev.type === 'context' && waking && dj.running() && !document.hidden) { toEngine(); return; }
    if (backend !== 'engine') return;
    switch (ev.type) {
        case 'tick': {
            if (ev.fileId !== currentId) return;
            engineTime = ev.position;
            const measured = !!ev.duration && ev.duration !== engineDuration;
            if (measured) engineDuration = ev.duration;
            announceTime(engineTime, false);
            // The file's own length replaces the collection's at once, as on <audio>'s durationchange.
            reportProgress(measured);
            if (net === 'buffering') setNet('');
            break;
        }
        case 'handover': {
            if (ev.from !== currentId) return;
            transitions.push({ from: ev.from, to: ev.to, gapMs: ev.gapMs, primed: true, at: 0, kind: ev.kind, engine: true });
            if (transitions.length > 20) transitions.shift();
            // The app moves on as it would at the end, and its play() of the
            // next file takes the deck that already plays.
            report(endAt != null ? 'previewEnd' : 'ended');
            break;
        }
        case 'ended':
            if (ev.fileId !== currentId) return;
            wantPlaying = false;
            over = { gen: generation, at: 0 };
            audio.pause();
            settled(0);
            report(endAt != null ? 'previewEnd' : 'ended');
            break;
        case 'context':
            parkIfSuspended();
            break;
        case 'starved':
            if (ev.fileId === currentId && wantPlaying) setNet('buffering');
            break;
        case 'net':
            if (ev.fileId !== currentId) return;
            if (!ev.state) retriedAuth = false; // it reads again: the next expiry is renewed too
            setNet(ev.state);
            break;
        case 'failed':
            if (ev.fileId !== currentId) return;
            if (ev.status === 401 || ev.status === 403) { engineAuthFailed(); return; }
            report('error');
            break;
    }
}

/** A read failed with an expired session mid-track: renew once, else wait for a sign-in. */
async function engineAuthFailed() {
    const gen = generation;
    if (!retriedAuth) {
        retriedAuth = true;
        const token = await (window.authRefreshToken?.() ?? Promise.resolve(null));
        if (gen !== generation) return;
        if (token) { dj.retry(); return; }
    }
    stalled = { at: engineTime, wasPlaying: wantPlaying };
    wantPlaying = false;
    dj.pause();
    audio.pause();
    report('unauthorized');
}

/** What the engine does now, for tests and diagnostics. */
export function engineState() {
    return { backend, parked, fileId: currentId, paused: !wantPlaying, enabled: engineEnabled(), broken: engineBroken, failed: [...engineFailed], ...dj.debug() };
}
