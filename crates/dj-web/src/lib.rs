//! The DJ engine on the web (ADR 20261220-83 §4), through wasm-bindgen. One module, used in two places:
//!
//! - the decode worker (`js/dj/decode-worker.js`) opens a [`WebDecoder`] per track, over the stream proxy or the
//!   prefetched `Blob`, and posts the frames it decodes;
//! - the `AudioWorkletProcessor` (`js/dj/engine-worklet.js`) runs a [`WebEngine`], pushes those frames into it and
//!   renders each 128-frame quantum.
//!
//! Ids are `u32` here so JS sees plain numbers, not `BigInt`s.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod fetch;
pub mod reader;

use tgd_dj_engine::decode::{Decoder, MediaSource, SeekableSource};
use tgd_dj_engine::eq::EqGains;
use tgd_dj_engine::{
    Beatgrid, CHANNELS, Engine, EngineError, Event, TrackPlan, TransitionKind, TransitionOptions,
};
use wasm_bindgen::prelude::*;

use crate::fetch::{Local, StreamThenBlob};
use crate::reader::{BlockReader, Fetch};

/// Bytes per range request. A minute of a 320 kbps MP3 is about 2.4 MB; 512 KB is 13 s of it, or 3 s of WAV.
const BLOCK: u64 = 512 * 1024;

/// One track being decoded in the worker.
#[wasm_bindgen]
pub struct WebDecoder {
    decoder: Decoder,
    requests: std::sync::Arc<std::sync::atomic::AtomicU32>,
    local: Local,
    scratch: Vec<f32>,
}

fn open<F: Fetch + Send + Sync + 'static>(
    fetch: F,
    local: Local,
    extension: Option<String>,
) -> Result<WebDecoder, JsError> {
    let reader = BlockReader::open(fetch, BLOCK).map_err(|e| JsError::new(&e.to_string()))?;
    let len = reader.len();
    let requests = reader.requests();
    let source: Box<dyn MediaSource> = Box::new(SeekableSource::new(reader, Some(len)));
    let decoder = Decoder::open(source, extension.as_deref())?;
    Ok(WebDecoder {
        decoder,
        requests,
        local,
        scratch: Vec::new(),
    })
}

#[wasm_bindgen]
impl WebDecoder {
    /// Opens the file behind the stream proxy URL `url`, or its downloaded copy when `blob` is given. `extension`
    /// (`"mp3"`, ...) is a hint for the probe.
    #[wasm_bindgen(js_name = openUrl)]
    pub fn open_url(
        url: String,
        blob: Option<web_sys::Blob>,
        extension: Option<String>,
    ) -> Result<WebDecoder, JsError> {
        let local = Local::default();
        if let Some(blob) = blob {
            local.set(blob);
        }
        open(StreamThenBlob::new(url, local.clone()), local, extension)
    }

    /// The file has been downloaded whole: every read from now on comes from `blob`.
    #[wasm_bindgen(js_name = useBlob)]
    pub fn use_blob(&self, blob: web_sys::Blob) {
        self.local.set(blob);
    }

    #[wasm_bindgen(js_name = sampleRate)]
    pub fn sample_rate(&self) -> u32 {
        self.decoder.sample_rate()
    }

    /// Seconds, when the container says.
    pub fn duration(&self) -> Option<f64> {
        self.decoder.duration()
    }

    /// Range requests made so far, for diagnostics.
    pub fn requests(&self) -> u32 {
        self.requests.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Moves to `seconds`, exactly.
    pub fn seek(&mut self, seconds: f64) -> Result<(), JsError> {
        Ok(self.decoder.seek(seconds)?)
    }

    /// Decodes about `frames` frames (whole packets, so a little more or less) as interleaved stereo. Empty at the
    /// end of the file.
    pub fn decode(&mut self, frames: u32) -> Result<Vec<f32>, JsError> {
        self.scratch.clear();
        let want = frames as usize * CHANNELS;
        while self.scratch.len() < want {
            if !self.decoder.next_block(&mut self.scratch)? {
                break;
            }
        }
        Ok(std::mem::take(&mut self.scratch))
    }
}

/// The HTTP status of the last failed range request, 0 when there was no answer at all (a dropped connection).
#[wasm_bindgen(js_name = lastHttpStatus)]
pub fn last_http_status() -> u16 {
    fetch::last_status()
}

/// The engine, in the audio worklet.
#[wasm_bindgen]
pub struct WebEngine {
    engine: Engine,
    scratch: Vec<f32>,
}

/// Event kinds in [`WebEngine::events`].
const STARTED: f64 = 1.0;
const ENDED: f64 = 2.0;
const FADE_STARTED: f64 = 3.0;
const STARVED: f64 = 4.0;

fn kind_code(k: TransitionKind) -> f64 {
    match k {
        TransitionKind::Gapless => 0.0,
        TransitionKind::Crossfade => 1.0,
        TransitionKind::BeatMatched => 2.0,
    }
}

fn plan(
    id: u32,
    sample_rate: u32,
    start: f64,
    end: Option<f64>,
    bpm: Option<f64>,
    grid_ms: Option<f64>,
) -> TrackPlan {
    TrackPlan {
        id: u64::from(id),
        sample_rate,
        start: start.max(0.0),
        end,
        grid: Beatgrid::from_traktor(bpm, grid_ms),
    }
}

fn engine_error(e: &EngineError) -> JsError {
    JsError::new(match e {
        EngineError::Fading => "fading",
        EngineError::NothingPlaying => "nothing playing",
        EngineError::UnknownTrack(_) => "unknown track",
    })
}

fn id32(id: u64) -> f64 {
    // Ids come in as u32, so they go out as one.
    id as f64
}

#[wasm_bindgen]
impl WebEngine {
    #[wasm_bindgen(constructor)]
    pub fn new(out_rate: u32) -> WebEngine {
        WebEngine {
            engine: Engine::new(out_rate, TransitionOptions::GAPLESS),
            scratch: Vec::new(),
        }
    }

    /// Mixes the next hand-overs: beat-matched or crossfaded (the defaults of ADR 83 §2) when `on`, gapless when
    /// not. A transition already planned keeps its plan.
    #[wasm_bindgen(js_name = setMix)]
    pub fn set_mix(&mut self, on: bool) {
        self.engine.set_options(if on {
            TransitionOptions::default()
        } else {
            TransitionOptions::GAPLESS
        });
    }

    /// Stops what plays and starts track `id`; the worker feeds it from `start`.
    pub fn play(
        &mut self,
        id: u32,
        sample_rate: u32,
        start: f64,
        end: Option<f64>,
        bpm: Option<f64>,
        grid_ms: Option<f64>,
    ) {
        self.engine
            .play(plan(id, sample_rate, start, end, bpm, grid_ms));
    }

    /// Queues track `id` after the playing one. Returns `[kind, inStart, fadeStart]`: kind 0 gapless, 1 crossfade,
    /// 2 beat-matched; the worker feeds it from `inStart`. Fails with "fading" during a crossfade: try again after
    /// the outgoing track ends.
    pub fn enqueue(
        &mut self,
        id: u32,
        sample_rate: u32,
        start: f64,
        end: Option<f64>,
        bpm: Option<f64>,
        grid_ms: Option<f64>,
    ) -> Result<Vec<f64>, JsError> {
        let t = self
            .engine
            .enqueue(plan(id, sample_rate, start, end, bpm, grid_ms))
            .map_err(|e| engine_error(&e))?;
        Ok(vec![kind_code(t.kind), t.in_start, t.fade_start])
    }

    /// Moves the playing track to `seconds`; the worker feeds it from there. Returns the queued track's new
    /// transition as in [`Self::enqueue`], or nothing when none is queued.
    pub fn seek(&mut self, seconds: f64) -> Result<Vec<f64>, JsError> {
        let t = self.engine.seek(seconds).map_err(|e| engine_error(&e))?;
        Ok(t.map(|t| vec![kind_code(t.kind), t.in_start, t.fade_start])
            .unwrap_or_default())
    }

    /// Moves the playing track's end point (gig preview on or off). Returns the queued track's new transition as
    /// [`Self::seek`] does.
    #[wasm_bindgen(js_name = setEnd)]
    pub fn set_end(&mut self, end: Option<f64>) -> Result<Vec<f64>, JsError> {
        let t = self.engine.set_end(end).map_err(|e| engine_error(&e))?;
        Ok(t.map(|t| vec![kind_code(t.kind), t.in_start, t.fade_start])
            .unwrap_or_default())
    }

    /// Drops the queued track.
    #[wasm_bindgen(js_name = clearNext)]
    pub fn clear_next(&mut self) -> Result<(), JsError> {
        self.engine.clear_next().map_err(|e| engine_error(&e))
    }

    pub fn stop(&mut self) {
        self.engine.stop();
    }

    /// The player's tempo control, for this track and the ones after it: 1.05 plays 5% faster.
    #[wasm_bindgen(js_name = setTempo)]
    pub fn set_tempo(&mut self, tempo: f64) {
        self.engine.set_player_tempo(tempo);
    }

    /// On, tempo changes keep the pitch; off, they change it like a turntable.
    #[wasm_bindgen(js_name = setKeyLock)]
    pub fn set_key_lock(&mut self, on: bool) {
        self.engine.set_key_lock(on);
    }

    /// The player's EQ in decibels, for this track and the ones after it; -60 or less kills a band.
    #[wasm_bindgen(js_name = setEq)]
    pub fn set_eq(&mut self, low: f32, mid: f32, high: f32) {
        self.engine.set_player_eq(EqGains::from_db(low, mid, high));
    }

    /// The tempo track `id` plays at now: the player's, or during a beat-matched fade and its glide, the matched one.
    pub fn tempo(&self, id: u32) -> Option<f64> {
        self.engine.tempo(u64::from(id))
    }

    pub fn pause(&mut self) {
        self.engine.pause();
    }

    pub fn resume(&mut self) {
        self.engine.resume();
    }

    /// Decoded frames for track `id`; frames for a track no longer loaded are dropped.
    pub fn push(&mut self, id: u32, frames: &[f32]) -> bool {
        self.engine.push(u64::from(id), frames).is_ok()
    }

    #[wasm_bindgen(js_name = endInput)]
    pub fn end_input(&mut self, id: u32) {
        let _ = self.engine.end_input(u64::from(id));
    }

    /// Frames the worker should decode for `id` now; -1 when it is not loaded.
    pub fn wants(&self, id: u32) -> f64 {
        self.engine.wants(u64::from(id)).map_or(-1.0, |n| n as f64)
    }

    /// The loaded tracks, the playing one first.
    pub fn loaded(&self) -> Vec<u32> {
        self.engine
            .loaded()
            .into_iter()
            .filter_map(|id| u32::try_from(id).ok())
            .collect()
    }

    pub fn current(&self) -> Option<u32> {
        self.engine.current().and_then(|id| u32::try_from(id).ok())
    }

    /// Where track `id` is, in its own seconds.
    pub fn position(&self, id: u32) -> Option<f64> {
        self.engine.position(u64::from(id))
    }

    /// Output frames rendered so far.
    pub fn clock(&self) -> f64 {
        self.engine.clock() as f64
    }

    /// One render quantum into the worklet's two planar channels.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        let frames = left.len().min(right.len());
        self.scratch.resize(frames * CHANNELS, 0.0);
        self.engine.render(&mut self.scratch);
        for (i, f) in self.scratch.as_chunks::<CHANNELS>().0.iter().enumerate() {
            left[i] = f[0];
            right[i] = f[1];
        }
    }

    /// What happened since the last call, five numbers each: `[code, id, to, kind, frame]`. Codes: 1 started,
    /// 2 ended, 3 fade started (`id` → `to`, `kind` as in [`Self::enqueue`]), 4 starved.
    pub fn events(&mut self) -> Vec<f64> {
        flatten(&self.engine.drain_events())
    }
}

fn flatten(events: &[Event]) -> Vec<f64> {
    let mut out = Vec::with_capacity(events.len() * 5);
    for e in events {
        let row = match *e {
            Event::Started { id, frame } => [STARTED, id32(id), 0.0, 0.0, frame as f64],
            Event::Ended { id, frame } => [ENDED, id32(id), 0.0, 0.0, frame as f64],
            Event::FadeStarted {
                from,
                to,
                kind,
                frame,
            } => [
                FADE_STARTED,
                id32(from),
                id32(to),
                kind_code(kind),
                frame as f64,
            ],
            Event::Starved { id, frame } => [STARVED, id32(id), 0.0, 0.0, frame as f64],
        };
        out.extend_from_slice(&row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_flatten_to_rows_of_five() {
        let rows = flatten(&[
            Event::Started { id: 3, frame: 10 },
            Event::FadeStarted {
                from: 3,
                to: 4,
                kind: TransitionKind::BeatMatched,
                frame: 20,
            },
        ]);
        assert_eq!(
            rows,
            vec![1.0, 3.0, 0.0, 0.0, 10.0, 3.0, 3.0, 4.0, 2.0, 20.0]
        );
    }

    #[test]
    fn a_gapless_hand_over_through_the_wrapper() {
        let mut e = WebEngine::new(48_000);
        e.play(1, 48_000, 0.0, Some(0.01), None, None);
        let t = e
            .enqueue(2, 48_000, 0.0, Some(1.0), None, None)
            .ok()
            .unwrap();
        assert_eq!(t[0], 0.0);
        assert!(e.push(1, &[0.5; 480 * 2]));
        e.end_input(1);
        assert!(e.push(2, &[0.25; 4800 * 2]));
        let (mut l, mut r) = (vec![0.0; 128], vec![0.0; 128]);
        for _ in 0..8 {
            e.render(&mut l, &mut r);
        }
        assert_eq!(e.current(), Some(2));
        assert!(!e.push(9, &[0.0; 2]));
        assert_eq!(e.wants(9), -1.0);
    }
}
