// The DJ engine's AudioWorkletProcessor (ADR 20261220-83 §4): runs the Rust
// Engine (WebEngine, in WASM) and renders every 128-frame quantum. The
// compiled module comes from the page in processorOptions, since a worklet
// cannot fetch. Decoded frames come from the decode worker over a
// MessageChannel; no SharedArrayBuffer, so the app needs no cross-origin
// isolation.
//
// From the page: port {port} · play {id, rate, start, end, bpm, gridMs}
//                · enqueue {id, …same, mix} · clearNext · seek {seconds} · setEnd {end}
//                · pause · resume · stop · mixer {tempo, keyLock, low, mid, high}
// To the page:   ready · enqueued {id, kind, inStart, fadeStart} · enqueueFailed {id, reason} · failedOp {op, reason}
//                · tick {clock, current, tempo, positions: [[id, seconds]…], events: [[code, id, to, kind, frame]…]}

import './text-polyfill.js';
import { initSync, WebEngine } from './tgd_dj_web.js';

const TICK_QUANTA = 8;   // ~21 ms at 48 kHz: events and positions to the page
const WANTS_QUANTA = 16; // ~43 ms: feed requests to the worker

class DjEngineProcessor extends AudioWorkletProcessor {
    constructor(options) {
        super();
        initSync({ module: options.processorOptions.module });
        this.engine = new WebEngine(sampleRate);
        this.worker = null;
        this.feeds = new Map(); // id -> { gen, got }
        this.gen = 0;
        this.quanta = 0;
        this.idle = false;
        this.port.onmessage = (e) => this.command(e.data);
        this.port.postMessage({ type: 'ready' });
    }

    command(m) {
        const e = this.engine;
        switch (m.type) {
            case 'port':
                this.worker = m.port;
                this.worker.onmessage = (ev) => this.fromWorker(ev.data);
                break;
            case 'play':
                this.dropAll();
                e.play(m.id, m.rate, m.start, m.end ?? undefined, m.bpm ?? undefined, m.gridMs ?? undefined);
                this.startFeed(m.id, m.start);
                break;
            case 'enqueue': {
                e.setMix(!!m.mix);
                const before = new Set(e.loaded());
                let t;
                try {
                    t = e.enqueue(m.id, m.rate, m.start, m.end ?? undefined, m.bpm ?? undefined, m.gridMs ?? undefined);
                } catch (err) {
                    this.port.postMessage({ type: 'enqueueFailed', id: m.id, reason: String(err?.message ?? err) });
                    return;
                }
                // A queued track it replaced is gone.
                const now = new Set(e.loaded());
                for (const id of before) if (!now.has(id)) this.drop(id);
                this.startFeed(m.id, t[1]);
                this.port.postMessage({ type: 'enqueued', id: m.id, kind: t[0], inStart: t[1], fadeStart: t[2] });
                break;
            }
            case 'clearNext': {
                const current = e.current();
                try { e.clearNext(); } catch { return; }
                for (const id of [...this.feeds.keys()]) if (id !== current) this.drop(id);
                break;
            }
            case 'seek':
            case 'setEnd': {
                const current = e.current();
                if (current == null) return;
                const next = e.loaded().find((id) => id !== current);
                let t;
                try {
                    t = m.type === 'seek' ? e.seek(m.seconds) : e.setEnd(m.end ?? undefined);
                } catch (err) {
                    this.port.postMessage({ type: 'failedOp', op: m.type, reason: String(err?.message ?? err) });
                    return;
                }
                if (m.type === 'seek') this.startFeed(current, Math.max(0, m.seconds));
                // The queued track was planned again on a fresh deck: feed it from its new start.
                if (next != null && t.length) {
                    this.startFeed(next, t[1]);
                    this.port.postMessage({ type: 'enqueued', id: next, kind: t[0], inStart: t[1], fadeStart: t[2] });
                }
                break;
            }
            case 'mixer':
                e.setTempo(m.tempo);
                e.setKeyLock(m.keyLock);
                e.setEq(m.low, m.mid, m.high);
                break;
            case 'pause': e.pause(); break;
            case 'resume': e.resume(); break;
            case 'stop': e.stop(); this.dropAll(); break;
        }
    }

    startFeed(id, at) {
        const gen = ++this.gen;
        this.feeds.set(id, { gen, got: 0 });
        this.worker?.postMessage({ type: 'start', id, gen, at });
        this.ask(id);
    }

    drop(id) {
        if (!this.feeds.delete(id)) return;
        this.worker?.postMessage({ type: 'drop', id });
    }

    dropAll() {
        for (const id of [...this.feeds.keys()]) this.drop(id);
    }

    fromWorker(m) {
        const f = this.feeds.get(m.id);
        if (!f || f.gen !== m.gen) return; // from before a seek, or for a track no longer loaded
        if (m.type === 'frames') {
            f.got += m.data.length / 2;
            this.engine.push(m.id, m.data);
        } else if (m.type === 'end') {
            this.engine.endInput(m.id);
        }
    }

    ask(id) {
        const f = this.feeds.get(id);
        const n = this.engine.wants(id);
        if (!f || n <= 0) return;
        this.worker?.postMessage({ type: 'wants', id, gen: f.gen, n, got: f.got });
    }

    process(_inputs, outputs) {
        const out = outputs[0];
        const left = out[0];
        const right = out[1] ?? out[0];
        this.engine.render(left, right);
        this.quanta++;
        if (this.quanta % WANTS_QUANTA === 0) {
            for (const id of this.feeds.keys()) this.ask(id);
        }
        if (this.quanta % TICK_QUANTA === 0) this.tick();
        return true;
    }

    tick() {
        const e = this.engine;
        const flat = e.events();
        const events = [];
        for (let i = 0; i + 4 < flat.length; i += 5) {
            events.push([flat[i], flat[i + 1], flat[i + 2], flat[i + 3], flat[i + 4]]);
            // An ended track is done with: its decoder can go.
            if (flat[i] === 2) this.drop(flat[i + 1]);
        }
        const positions = [];
        for (const id of e.loaded()) positions.push([id, e.position(id) ?? 0]);
        // Nothing loaded and nothing new: the page has heard that already.
        if (!events.length && !positions.length) {
            if (this.idle) return;
            this.idle = true;
        } else {
            this.idle = false;
        }
        const current = e.current() ?? null;
        const tempo = current == null ? 1 : e.tempo(current) ?? 1;
        this.port.postMessage({ type: 'tick', clock: e.clock(), current, tempo, positions, events });
    }
}

registerProcessor('dj-engine', DjEngineProcessor);
