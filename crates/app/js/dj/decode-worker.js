// The DJ engine's decode worker (ADR 20261220-83 §4). It opens each track
// with the Rust decoder (WebDecoder, in WASM) over the stream proxy, read with
// synchronous range requests, or over the prefetched Blob (from the start, or
// from the moment its download completes), and posts decoded frames straight to the audio worklet through a MessageChannel, as fast as the
// engine asks for them.
//
// From the page:     init {module, port} · open {id, url, blob} · blob {id, blob} · close {id} · retry {id}
// To the page:       opened {id, rate, duration, ms, requests} · failed {id, status, message}
//                    · net {id, state}   ('' | 'reconnecting')
// From the worklet:  start {id, gen, at} · wants {id, gen, n, got} · drop {id}
// To the worklet:    frames {id, gen, data} · end {id, gen}

import { initSync, WebDecoder, lastHttpStatus } from './tgd_dj_web.js';

const tracks = new Map(); // id -> { url, blob, dec, rate, gen, at, sent, ended, waitingAuth, retry }
let worklet = null;

const MAX_RECONNECT_MS = 15_000;

self.onmessage = (e) => {
    const m = e.data;
    switch (m.type) {
        case 'init':
            initSync({ module: m.module });
            worklet = m.port;
            worklet.onmessage = (ev) => fromWorklet(ev.data);
            break;
        case 'open': open(m); break;
        case 'close': close(m.id); break;
        case 'blob': useBlob(m); break;
        case 'retry': {
            const t = tracks.get(m.id);
            if (t && !t.dec) { t.waitingAuth = false; reopen(m.id, t); }
            break;
        }
    }
};

// The prefetched copy needs no network; a Blob that cannot be read falls back to the stream.
const decoderFor = (t) => WebDecoder.openUrl(t.url, t.blob, null);

/** The file has been downloaded: read on from the copy, without the network. */
function useBlob({ id, blob }) {
    const t = tracks.get(id);
    if (!t) return;
    t.blob = blob;
    if (t.dec) { t.dec.useBlob(blob); return; }
    // Waiting for the network, or for a sign-in, to read on: neither matters now.
    clearTimeout(t.retry?.timer);
    t.waitingAuth = false;
    reopen(id, t);
}

function open({ id, url, blob }) {
    const t = { url, blob: blob ?? null, dec: null, rate: 0, gen: -1, at: 0, sent: 0, ended: false, waitingAuth: false, retry: null };
    tracks.set(id, t);
    const t0 = performance.now();
    try {
        t.dec = decoderFor(t);
    } catch (err) {
        tracks.delete(id);
        postMessage({ type: 'failed', id, status: lastHttpStatus(), message: String(err?.message ?? err) });
        return;
    }
    t.rate = t.dec.sampleRate();
    postMessage({
        type: 'opened', id, rate: t.rate, duration: t.dec.duration() ?? null,
        ms: performance.now() - t0, requests: t.dec.requests(),
    });
}

function close(id) {
    const t = tracks.get(id);
    if (!t) return;
    clearTimeout(t.retry?.timer);
    t.dec?.free();
    tracks.delete(id);
}

function fromWorklet(m) {
    const t = tracks.get(m.id);
    if (!t) return;
    switch (m.type) {
        case 'start':
            t.gen = m.gen;
            t.at = m.at;
            t.sent = 0;
            t.ended = false;
            if (!t.dec) return; // reconnecting: reopen() seeks to t.at
            try { t.dec.seek(m.at); } catch (err) { failed(m.id, t, err); }
            break;
        case 'wants': feed(m.id, t, m); break;
        case 'drop': close(m.id); break;
    }
}

/** Decodes what the worklet asks for, minus what is already on its way. */
function feed(id, t, { gen, n, got }) {
    if (gen !== t.gen || t.ended || !t.dec || t.waitingAuth) return;
    let need = n - (t.sent - got);
    // Half a second per message keeps each post small and the worklet's push short.
    const chunk = Math.max(4096, Math.round(t.rate / 2));
    while (need > 0) {
        let data;
        try {
            data = t.dec.decode(Math.min(need, chunk));
        } catch (err) {
            failed(id, t, err);
            return;
        }
        if (data.length === 0) {
            t.ended = true;
            worklet.postMessage({ type: 'end', id, gen });
            return;
        }
        const frames = data.length / 2;
        t.sent += frames;
        need -= frames;
        worklet.postMessage({ type: 'frames', id, gen, data }, [data.buffer]);
    }
}

/** Where decoding has got to, in track seconds: where a new decoder picks up. */
const decodedAt = (t) => t.at + t.sent / t.rate;

function failed(id, t, err) {
    const status = lastHttpStatus();
    const at = decodedAt(t);
    t.dec?.free();
    t.dec = null;
    if (status === 401 || status === 403) {
        // The page renews the session and sends retry.
        t.waitingAuth = true;
        t.resumeAt = at;
        postMessage({ type: 'failed', id, status, message: String(err?.message ?? err) });
        return;
    }
    if (status >= 400 && status < 500) {
        tracks.delete(id);
        postMessage({ type: 'failed', id, status, message: String(err?.message ?? err) });
        return;
    }
    // No answer, or a server error: the network. Reconnect where decoding stopped, with backoff.
    const attempt = (t.retry?.attempt ?? 0) + 1;
    const delay = Math.min(MAX_RECONNECT_MS, 500 * 2 ** (attempt - 1));
    t.resumeAt = at;
    t.retry = { attempt, timer: setTimeout(() => reopen(id, t), delay) };
    postMessage({ type: 'net', id, state: 'reconnecting' });
}

function reopen(id, t) {
    if (tracks.get(id) !== t) return;
    const at = t.resumeAt ?? decodedAt(t);
    try {
        t.dec = decoderFor(t);
        t.dec.seek(at);
    } catch (err) {
        t.dec?.free();
        t.dec = null;
        failed(id, t, err);
        return;
    }
    // Frames already sent stay counted: the next ones continue from `at`.
    t.at = at - t.sent / t.rate;
    t.retry = null;
    t.resumeAt = null;
    postMessage({ type: 'net', id, state: '' });
}
