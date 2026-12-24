// The page's side of the DJ engine (ADR 20261220-83 §4): one AudioContext,
// the engine's AudioWorkletNode, and the decode worker, wired to each other by
// a MessageChannel so decoded frames never pass through the page. player.js
// drives it with file ids; this module maps them to the engine's numeric
// track ids, one per load.
//
// The WASM module is compiled once here and handed to the worker and the
// worklet. Anything that fails while starting (no AudioWorklet, no WASM, a
// module the worklet will not take) makes start() resolve false, and
// player.js stays on <audio>.

const BASE = new URL('./', import.meta.url).href;

let starting = null;
let ctx = null;
let node = null;
let worker = null;

let nextId = 1;
const tracks = new Map();   // engine id -> { fileId, rate, duration, info, mix }
const opening = new Map();  // engine id -> { resolve, reject }
let currentId = null;       // engine id of the track that plays: loaded with load(), or handed over to
let fadingOut = null;       // engine id of a fade's outgoing track, until it ends
let queued = null;          // { id, info } waiting for the engine to take it (enqueue refused while fading)
let ops = Promise.resolve();

let listener = () => {};
const last = { clock: 0, current: null, tempo: 1, positions: new Map() };
let mixer = null;           // the last setMixer(), for an engine that starts after it
const stats = { opens: [], transitions: [] };

/** Starts the engine once. Resolves true when it can play, false when the page should use <audio>. */
export function start() {
    starting ??= boot().then(() => true, (err) => {
        console.warn('DJ engine unavailable, playing through <audio>:', err);
        return false;
    });
    return starting;
}

async function boot() {
    if (typeof AudioWorkletNode === 'undefined' || typeof WebAssembly === 'undefined') {
        throw new Error('no AudioWorklet or WebAssembly');
    }
    const module = await WebAssembly.compileStreaming(fetch(BASE + 'tgd_dj_web_bg.wasm'));
    ctx = new AudioContext({ latencyHint: 'playback' });
    await ctx.audioWorklet.addModule(BASE + 'engine-worklet.js');
    node = new AudioWorkletNode(ctx, 'dj-engine', {
        numberOfInputs: 0,
        numberOfOutputs: 1,
        outputChannelCount: [2],
        processorOptions: { module },
    });
    const ready = new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error('the worklet did not start')), 5_000);
        node.port.onmessage = (e) => {
            if (e.data?.type === 'ready') { clearTimeout(timer); resolve(); }
        };
        node.onprocessorerror = (e) => { clearTimeout(timer); reject(e); };
    });
    await ready;
    node.port.onmessage = (e) => fromWorklet(e.data);
    node.connect(ctx.destination);
    if (mixer) send({ type: 'mixer', ...mixer });
    ctx.onstatechange = () => listener({ type: 'context', state: ctx.state });

    worker = new Worker(BASE + 'decode-worker.js', { type: 'module' });
    worker.onmessage = (e) => fromWorker(e.data);
    const channel = new MessageChannel();
    worker.postMessage({ type: 'init', module, port: channel.port1 }, [channel.port1]);
    node.port.postMessage({ type: 'port', port: channel.port2 }, [channel.port2]);
}

/** Called with every change: { type: 'tick' | 'started' | 'handover' | 'ended' | 'failed' | 'net' | 'context', ... } */
export function subscribe(fn) {
    listener = fn;
}

/** Whether the audio output runs. A platform may suspend it: mobile Safari does in the background. */
export const running = () => ctx?.state === 'running';

/** Asks for the output to run again; resolves with whether it does within `ms`. */
export async function wake(ms = 1_000) {
    if (!ctx) return false;
    if (!running()) await Promise.race([ctx.resume().catch(() => {}), new Promise((r) => setTimeout(r, ms))]);
    return running();
}

const send = (m) => node?.port.postMessage(m);

function serial(fn) {
    const run = ops.then(fn, fn);
    ops = run.catch(() => {});
    return run;
}

function open(fileId, info) {
    const id = nextId++;
    tracks.set(id, { fileId, rate: 0, duration: null, info });
    return new Promise((resolve, reject) => {
        opening.set(id, { resolve, reject });
        worker.postMessage({ type: 'open', id, url: info.url, blob: info.blob ?? null });
    }).then((t) => ({ id, ...t }));
}

function forget(id) {
    if (id == null || !tracks.has(id)) return;
    tracks.delete(id);
    worker.postMessage({ type: 'close', id });
}

const planOf = (id, t, start) => ({
    id, rate: t.rate, start,
    // A track that plays to its file's end still needs an end for a fade to be planned into the next.
    end: t.info.end ?? t.duration ?? null,
    bpm: t.info.bpm ?? null, gridMs: t.info.gridMs ?? null,
});

/**
 * Loads `fileId` and plays it from `info.start`, or holds it there when
 * `playing()`, asked once the file is open, says no. `info`: { url, blob, start, end, bpm, gridMs }. Resolves with the
 * engine id; rejects with { status } when the file cannot be opened.
 */
export function load(fileId, info, playing) {
    // Resumed inside the click that started it, before anything awaits.
    if (playing() && ctx.state !== 'running') ctx.resume().catch(() => {});
    return serial(async () => {
        const old = [...tracks.keys()];
        queued = null;
        const t = await open(fileId, info);
        for (const id of old) forget(id);
        fadingOut = null;
        currentId = t.id;
        const track = tracks.get(t.id);
        send({ type: 'play', ...planOf(t.id, track, Math.max(0, info.start ?? 0)) });
        send({ type: playing() ? 'resume' : 'pause' });
        return t.id;
    });
}

/**
 * Queues `fileId` to follow the loaded track, replacing a queued one. `mix`
 * crossfades or beat-matches (ADR 83 §2) instead of following gaplessly.
 */
export function queue(fileId, info, mix) {
    return serial(async () => {
        if (currentId == null) return;
        const waiting = () => [...tracks.keys()].filter((id) => id !== currentId && id !== fadingOut);
        const same = waiting().map((id) => tracks.get(id)).find((t) => t.fileId === fileId
            && t.info.start === info.start && t.info.end === info.end && t.mix === mix);
        if (same) return;
        const t = await open(fileId, info);
        if (currentId == null) { forget(t.id); return; }
        // The one it replaces goes, or asking for that one again would find it still here.
        for (const id of waiting()) if (id !== t.id) forget(id);
        const track = tracks.get(t.id);
        if (track) track.mix = mix;
        queued = { id: t.id, mix };
        sendQueued();
    });
}

function sendQueued() {
    if (!queued) return;
    const t = tracks.get(queued.id);
    if (!t) { queued = null; return; }
    send({ type: 'enqueue', mix: queued.mix, ...planOf(queued.id, t, Math.max(0, t.info.start ?? 0)) });
}

/** Drops the queued track: the loaded one plays to its own end. */
export function clearQueue() {
    return serial(async () => {
        queued = null;
        send({ type: 'clearNext' });
        for (const id of [...tracks.keys()]) if (id !== currentId && id !== fadingOut) forget(id);
    });
}

export function pause() { send({ type: 'pause' }); }

export function resume() {
    if (ctx.state !== 'running') ctx.resume().catch(() => {});
    send({ type: 'resume' });
}

/** The player's tempo, key lock and EQ, for every track: { tempo, keyLock, low, mid, high }, the bands in dB. */
export function setMixer(m) {
    mixer = m;
    last.tempo = m.tempo; // no tick says so while paused; during a fade the next one corrects it
    send({ type: 'mixer', ...m });
}

export function seek(seconds) { send({ type: 'seek', seconds: Math.max(0, seconds) }); }

export function setEnd(end) {
    const t = tracks.get(currentId);
    if (t) t.info = { ...t.info, end: end ?? null };
    send({ type: 'setEnd', end: end ?? t?.duration ?? null });
}

export function stop() {
    queued = null;
    if (node) send({ type: 'stop' });
    if (worker) for (const id of [...tracks.keys()]) forget(id);
    currentId = null;
    fadingOut = null;
    last.current = null;
    last.positions.clear();
}

/** `fileId` has been downloaded whole: whatever is loaded of it reads from `blob` from now on. */
export function useBlob(fileId, blob) {
    for (const [id, t] of tracks) {
        if (t.fileId !== fileId || t.info.blob) continue;
        t.info = { ...t.info, blob };
        worker?.postMessage({ type: 'blob', id, blob });
    }
}

/** Renews a stalled track's reads after a sign-in. */
export function retry() {
    if (worker) for (const id of tracks.keys()) worker.postMessage({ type: 'retry', id });
}

/** The file the engine plays now, and where. */
export function now() {
    const id = last.current;
    const t = id != null ? tracks.get(id) : null;
    return t ? { fileId: t.fileId, position: last.positions.get(id) ?? 0, duration: t.duration ?? 0, tempo: last.tempo, id } : null;
}

export function fileOf(id) {
    return tracks.get(id)?.fileId ?? null;
}

/** For tests and diagnostics. */
export function debug() {
    return {
        running: ctx?.state ?? null,
        sampleRate: ctx?.sampleRate ?? null,
        clock: last.clock,
        current: now(),
        loaded: [...tracks.entries()].map(([id, t]) => ({ id, fileId: t.fileId, rate: t.rate })),
        opens: stats.opens.slice(),
        transitions: stats.transitions.slice(),
    };
}

function fromWorker(m) {
    switch (m.type) {
        case 'opened': {
            const t = tracks.get(m.id);
            if (t) { t.rate = m.rate; t.duration = m.duration; }
            stats.opens.push({ fileId: t?.fileId, ms: Math.round(m.ms), requests: m.requests });
            if (stats.opens.length > 20) stats.opens.shift();
            opening.get(m.id)?.resolve({ rate: m.rate, duration: m.duration });
            opening.delete(m.id);
            break;
        }
        case 'failed': {
            const p = opening.get(m.id);
            if (p) {
                opening.delete(m.id);
                tracks.delete(m.id);
                p.reject({ status: m.status, message: m.message });
                return;
            }
            listener({ type: 'failed', fileId: fileOf(m.id), status: m.status, message: m.message });
            break;
        }
        case 'net':
            listener({ type: 'net', fileId: fileOf(m.id), state: m.state });
            break;
    }
}

const KINDS = ['gapless', 'crossfade', 'beatmatched'];

function fromWorklet(m) {
    switch (m.type) {
        case 'enqueued':
            if (queued?.id === m.id) queued = null;
            listener({ type: 'queued', fileId: fileOf(m.id), kind: KINDS[m.kind], inStart: m.inStart, fadeStart: m.fadeStart });
            break;
        case 'enqueueFailed':
            // Refused during a crossfade: sent again when the outgoing track ends.
            if (m.reason !== 'fading' && queued?.id === m.id) queued = null;
            break;
        case 'tick':
            onTick(m);
            break;
    }
}

function onTick(m) {
    const rate = ctx.sampleRate;
    last.clock = m.clock;
    last.current = m.current;
    last.tempo = m.tempo;
    last.positions = new Map(m.positions);
    // Engine order: a gapless hand-over is Ended(old) then Started(new) on the
    // same frame; a fade is FadeStarted then Started(new), and Ended(old) when
    // the fade is over.
    const ended = new Map(); // engine id -> frame
    for (const [code, id, to, kind, frame] of m.events) {
        if (code === 1) {
            if (id !== currentId && currentId != null && tracks.has(id)) {
                const from = currentId;
                const gap = ended.has(from) ? frame - ended.get(from) : 0;
                handover(from, id, 'gapless', frame, rate, gap);
                if (ended.has(from)) forget(from);
            }
            listener({ type: 'started', fileId: fileOf(id) });
        } else if (code === 2) {
            ended.set(id, frame);
            const fileId = fileOf(id);
            const next = m.current != null && m.current !== id && tracks.has(m.current);
            if (id === currentId && !next) {
                currentId = null;
                listener({ type: 'ended', fileId });
            }
            if (id === fadingOut) fadingOut = null;
            if (id !== currentId) forget(id);
            if (queued) sendQueued();
        } else if (code === 3) {
            if (to !== currentId) {
                fadingOut = id;
                handover(id, to, KINDS[kind], frame, rate, 0);
            }
        } else if (code === 4) {
            listener({ type: 'starved', fileId: fileOf(id) });
        }
    }
    const t = now();
    listener({ type: 'tick', ...(t ?? {}), playing: m.current != null });
}

function handover(from, to, kind, frame, rate, gapFrames) {
    if (from == null || to == null) return;
    const fromFile = fileOf(from);
    currentId = to;
    const gapMs = (gapFrames / rate) * 1000;
    stats.transitions.push({ from: fromFile, to: fileOf(to), kind, frame, gapMs });
    if (stats.transitions.length > 20) stats.transitions.shift();
    listener({ type: 'handover', from: fromFile, to: fileOf(to), kind, frame, gapMs });
}
