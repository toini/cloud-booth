//! The DJ engine for Android's `EnginePlayer` (ADR 20261220-83 §5). Kotlin's audio thread only calls
//! [`DjPlayer::render`]; everything else runs here: one feeder thread per loaded track decodes from the cast relay
//! ([`TicketStream`]) and pushes as the engine asks. `play` and `enqueue` open the stream and block, so Kotlin calls
//! them off the main thread.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use tgd_dj_engine::decode::{Decoder, SeekableSource};
use tgd_dj_engine::eq::EqGains;
use tgd_dj_engine::{
    Beatgrid, CHANNELS, Engine, EngineError, Event, TrackId, TrackPlan, TransitionKind,
    TransitionOptions,
};

use crate::TgdError;
use crate::http::{Http, ReqwestHttp};
use crate::stream::{TicketStream, unreachable};

/// Kotlin's side: stream URLs minted with the signed-in person's token (`TgdRepository.streamUrl`).
#[uniffi::export(with_foreign)]
pub trait StreamUrls: Send + Sync {
    /// A cast-ticket URL for `file_id`; `fresh` skips a cached ticket.
    fn stream_url(&self, file_id: String, fresh: bool) -> Result<String, TgdError>;
}

/// One queued item, as `EnginePlayer` hands it over.
#[derive(Debug, Clone, uniffi::Record)]
pub struct DjItem {
    /// The player's own id for this queue entry; events carry it.
    pub id: u64,
    pub file_id: String,
    pub mime_type: String,
    pub start_ms: u64,
    /// Where it stops; `None` plays to the end of the file.
    pub end_ms: Option<u64>,
    pub bpm: Option<f64>,
    /// Start of the beatgrid cue (`CUE_V2 TYPE="4"`), in ms.
    pub grid_ms: Option<f64>,
    /// Crossfade into this item, on the beat when both have a grid; else it follows gaplessly.
    pub mix: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DjTransitionKind {
    Gapless,
    Crossfade,
    BeatMatched,
}

#[derive(Debug, Clone, PartialEq, uniffi::Enum)]
pub enum DjEvent {
    /// An item became audible.
    Started { id: u64 },
    /// An item stopped: its end point, or the end of its file.
    Ended { id: u64 },
    FadeStarted {
        from: u64,
        to: u64,
        kind: DjTransitionKind,
    },
    /// An item ran out of decoded audio (a slow network) and is silent until more arrives.
    Starved { id: u64 },
    /// An item's stream or decoder failed; it will not play further.
    Failed { id: u64, detail: String },
}

/// What a feeder thread is told from outside.
struct Feeder {
    /// Bumped by every seek, so frames decoded before it are dropped. Changes only under `seek_to`'s lock.
    generation: AtomicU64,
    seek_to: Mutex<Option<f64>>,
    stop: AtomicBool,
}

struct Shared {
    engine: Mutex<Engine>,
    feeders: Mutex<HashMap<TrackId, Arc<Feeder>>>,
    /// Each loaded item's length from its decoder, in seconds.
    durations: Mutex<HashMap<TrackId, f64>>,
    failures: Mutex<Vec<DjEvent>>,
    scratch: Mutex<Vec<f32>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(uniffi::Object)]
pub struct DjPlayer {
    shared: Arc<Shared>,
    http: Arc<dyn Http>,
    urls: Arc<dyn StreamUrls>,
}

/// At most this many seconds are decoded per push, so the audio thread never waits long on the engine's lock.
const PUSH_SECONDS: f64 = 0.5;
/// How long a feeder with nothing to do sleeps.
const IDLE: Duration = Duration::from_millis(20);

#[uniffi::export]
impl DjPlayer {
    /// `out_rate` is the `AudioTrack`'s sample rate.
    #[uniffi::constructor]
    pub fn new(out_rate: u32, urls: Arc<dyn StreamUrls>) -> Result<Arc<Self>, TgdError> {
        let http = ReqwestHttp::new().map_err(|detail| TgdError::Network { detail })?;
        Ok(Self::with_http(out_rate, urls, Arc::new(http)))
    }

    /// Plays `item` now, dropping whatever played or was queued. Blocks while the stream opens.
    pub fn play(&self, item: DjItem) -> Result<(), TgdError> {
        let (decoder, plan) = self.open(&item)?;
        let mut engine = lock(&self.shared.engine);
        for id in engine.loaded() {
            self.stop_feeder(id);
        }
        engine.play(plan);
        drop(engine);
        self.spawn_feeder(item.id, decoder, None);
        Ok(())
    }

    /// Queues `item` after the playing one, replacing a queued one, and returns how it will follow. Blocks while the
    /// stream opens.
    pub fn enqueue(&self, item: DjItem) -> Result<DjTransitionKind, TgdError> {
        let (decoder, plan) = self.open(&item)?;
        let mut engine = lock(&self.shared.engine);
        let current = engine
            .current()
            .ok_or_else(|| playback("nothing is playing"))?;
        engine.set_options(if item.mix {
            TransitionOptions::default()
        } else {
            TransitionOptions::GAPLESS
        });
        let replaced: Vec<TrackId> = engine
            .loaded()
            .into_iter()
            .filter(|id| *id != current)
            .collect();
        let t = engine.enqueue(plan).map_err(engine_error)?;
        for id in replaced {
            self.stop_feeder(id);
        }
        drop(engine);
        self.spawn_feeder(item.id, decoder, Some(t.in_start));
        Ok(kind(t.kind))
    }

    /// Drops the queued item. Fails while a crossfade into it is under way.
    pub fn clear_next(&self) -> Result<(), TgdError> {
        let mut engine = lock(&self.shared.engine);
        let current = engine.current();
        engine.clear_next().map_err(engine_error)?;
        for id in self.feeder_ids() {
            if Some(id) != current {
                self.stop_feeder(id);
            }
        }
        Ok(())
    }

    /// Moves the playing item to `position_ms`; a queued one is planned again.
    pub fn seek(&self, position_ms: u64) -> Result<(), TgdError> {
        let mut engine = lock(&self.shared.engine);
        let current = engine
            .current()
            .ok_or_else(|| playback("nothing is playing"))?;
        let seconds = position_ms as f64 / 1000.0;
        let next = engine.seek(seconds).map_err(engine_error)?;
        let feeders = lock(&self.shared.feeders);
        if let Some(f) = feeders.get(&current) {
            f.restart_at(seconds);
        }
        if let Some(t) = next {
            for (id, f) in feeders.iter() {
                if *id != current {
                    f.restart_at(t.in_start);
                }
            }
        }
        Ok(())
    }

    /// Moves the playing item's end, as when gig preview is turned on or off; `None` is the end of its file. A queued
    /// item is planned again.
    pub fn set_end(&self, end_ms: Option<u64>) -> Result<(), TgdError> {
        let mut engine = lock(&self.shared.engine);
        let current = engine
            .current()
            .ok_or_else(|| playback("nothing is playing"))?;
        let end = end_ms
            .map(|ms| ms as f64 / 1000.0)
            .or_else(|| lock(&self.shared.durations).get(&current).copied());
        if let Some(t) = engine.set_end(end).map_err(engine_error)? {
            for (id, f) in lock(&self.shared.feeders).iter() {
                if *id != current {
                    f.restart_at(t.in_start);
                }
            }
        }
        Ok(())
    }

    pub fn stop(&self) {
        let mut engine = lock(&self.shared.engine);
        engine.stop();
        for id in self.feeder_ids() {
            self.stop_feeder(id);
        }
    }

    pub fn pause(&self) {
        lock(&self.shared.engine).pause();
    }

    pub fn resume(&self) {
        lock(&self.shared.engine).resume();
    }

    /// The next `frames` of output: interleaved stereo 32-bit floats, little-endian, for
    /// `AudioTrack.write(ByteBuffer, …)` with `ENCODING_PCM_FLOAT`.
    pub fn render(&self, frames: u32) -> Vec<u8> {
        let mut scratch = lock(&self.shared.scratch);
        scratch.resize(frames as usize * CHANNELS, 0.0);
        lock(&self.shared.engine).render(&mut scratch);
        scratch.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    /// Everything that happened since the last call, in order; failures last.
    pub fn events(&self) -> Vec<DjEvent> {
        let mut events: Vec<DjEvent> = lock(&self.shared.engine)
            .drain_events()
            .into_iter()
            .map(|e| match e {
                Event::Started { id, .. } => DjEvent::Started { id },
                Event::Ended { id, .. } => DjEvent::Ended { id },
                Event::FadeStarted {
                    from, to, kind: k, ..
                } => DjEvent::FadeStarted {
                    from,
                    to,
                    kind: kind(k),
                },
                Event::Starved { id, .. } => DjEvent::Starved { id },
            })
            .collect();
        events.append(&mut lock(&self.shared.failures));
        for event in &events {
            if let DjEvent::Ended { id } | DjEvent::Failed { id, .. } = event {
                self.stop_feeder(*id);
                lock(&self.shared.durations).remove(id);
            }
        }
        events
    }

    /// How long item `id` is, from its file (the collection's PLAYTIME can be off), once it has been opened.
    pub fn duration_ms(&self, id: u64) -> Option<u64> {
        lock(&self.shared.durations)
            .get(&id)
            .map(|s| (s * 1000.0) as u64)
    }

    /// The playing item.
    pub fn current(&self) -> Option<u64> {
        lock(&self.shared.engine).current()
    }

    /// Where item `id` is, in ms of its own timeline.
    pub fn position_ms(&self, id: u64) -> Option<u64> {
        lock(&self.shared.engine)
            .position(id)
            .map(|s| (s.max(0.0) * 1000.0) as u64)
    }

    /// Three-band EQ for item `id`, in dB; -60 or below kills a band.
    pub fn set_eq(&self, id: u64, low_db: f32, mid_db: f32, high_db: f32) -> Result<(), TgdError> {
        lock(&self.shared.engine)
            .set_eq(id, EqGains::from_db(low_db, mid_db, high_db))
            .map_err(engine_error)
    }

    /// Playback speed of item `id`, 1.0 = its own tempo (clamped to 0.5-2).
    pub fn set_tempo(&self, id: u64, tempo: f64) -> Result<(), TgdError> {
        lock(&self.shared.engine)
            .set_tempo(id, tempo)
            .map_err(engine_error)
    }

    /// Key lock keeps the pitch when the tempo changes. On by default.
    pub fn set_key_lock(&self, on: bool) {
        lock(&self.shared.engine).set_key_lock(on);
    }
}

impl Drop for DjPlayer {
    fn drop(&mut self) {
        for id in self.feeder_ids() {
            self.stop_feeder(id);
        }
    }
}

impl Feeder {
    fn restart_at(&self, seconds: f64) {
        let mut seek_to = lock(&self.seek_to);
        *seek_to = Some(seconds);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    /// The generation and the seek that began it, if it is still to be done. Read apart, a seek that lands in between
    /// is done under the old generation, and its first frames are dropped.
    fn take_seek(&self) -> (u64, Option<f64>) {
        let mut seek_to = lock(&self.seek_to);
        (self.generation.load(Ordering::SeqCst), seek_to.take())
    }
}

impl DjPlayer {
    pub(crate) fn with_http(
        out_rate: u32,
        urls: Arc<dyn StreamUrls>,
        http: Arc<dyn Http>,
    ) -> Arc<Self> {
        let mut engine = Engine::new(out_rate, TransitionOptions::default());
        engine.set_key_lock(true);
        Arc::new(Self {
            shared: Arc::new(Shared {
                engine: Mutex::new(engine),
                feeders: Mutex::new(HashMap::new()),
                durations: Mutex::new(HashMap::new()),
                failures: Mutex::new(Vec::new()),
                scratch: Mutex::new(Vec::new()),
            }),
            http,
            urls,
        })
    }

    fn open(&self, item: &DjItem) -> Result<(Decoder, TrackPlan), TgdError> {
        let urls = self.urls.clone();
        let file_id = item.file_id.clone();
        let mint = Box::new(move |fresh: bool| {
            urls.stream_url(file_id.clone(), fresh)
                .map_err(|e| match e {
                    TgdError::Network { detail } => unreachable(detail),
                    e => io::Error::other(e.to_string()),
                })
        });
        let stream = TicketStream::open(self.http.clone(), mint).map_err(|e| match e.kind() {
            io::ErrorKind::NotConnected => TgdError::Network {
                detail: e.to_string(),
            },
            _ => playback(&e.to_string()),
        })?;
        let len = stream.len();
        let mut decoder = Decoder::open(
            Box::new(SeekableSource::new(stream, len)),
            extension(&item.mime_type),
        )
        .map_err(|e| playback(&e.to_string()))?;
        if let Some(seconds) = decoder.duration() {
            lock(&self.shared.durations).insert(item.id, seconds);
        }
        let start = item.start_ms as f64 / 1000.0;
        if start > 0.0 {
            decoder.seek(start).map_err(|e| playback(&e.to_string()))?;
        }
        let plan = TrackPlan {
            id: item.id,
            sample_rate: decoder.sample_rate(),
            start,
            end: item
                .end_ms
                .map(|ms| ms as f64 / 1000.0)
                .or_else(|| decoder.duration()),
            grid: Beatgrid::from_traktor(item.bpm, item.grid_ms),
        };
        Ok((decoder, plan))
    }

    fn feeder_ids(&self) -> Vec<TrackId> {
        lock(&self.shared.feeders).keys().copied().collect()
    }

    fn stop_feeder(&self, id: TrackId) {
        if let Some(f) = lock(&self.shared.feeders).remove(&id) {
            f.stop.store(true, Ordering::SeqCst);
        }
    }

    fn spawn_feeder(&self, id: TrackId, decoder: Decoder, seek_to: Option<f64>) {
        let feeder = Arc::new(Feeder {
            generation: AtomicU64::new(0),
            seek_to: Mutex::new(seek_to),
            stop: AtomicBool::new(false),
        });
        if let Some(old) = lock(&self.shared.feeders).insert(id, feeder.clone()) {
            old.stop.store(true, Ordering::SeqCst);
        }
        let shared = self.shared.clone();
        let spawned = thread::Builder::new()
            .name(format!("dj-feed-{id}"))
            .spawn(move || feed(&shared, id, &feeder, decoder));
        if let Err(e) = spawned {
            lock(&self.shared.failures).push(DjEvent::Failed {
                id,
                detail: e.to_string(),
            });
        }
    }
}

/// Decodes track `id` and pushes it as the engine asks, until it is stopped or unloaded.
fn feed(shared: &Shared, id: TrackId, feeder: &Feeder, mut decoder: Decoder) {
    let rate = f64::from(decoder.sample_rate());
    let mut block = Vec::new();
    let mut ended = false;
    let fail = |detail: String| lock(&shared.failures).push(DjEvent::Failed { id, detail });
    while !feeder.stop.load(Ordering::SeqCst) {
        let (generation, seek_to) = feeder.take_seek();
        if let Some(seconds) = seek_to {
            if let Err(e) = decoder.seek(seconds) {
                fail(e.to_string());
                return;
            }
            ended = false;
        }
        let wants = lock(&shared.engine).wants(id);
        let want = match wants {
            None => return,
            Some(_) if ended => 0,
            Some(n) => n.min((PUSH_SECONDS * rate) as usize),
        };
        if want == 0 {
            thread::sleep(IDLE);
            continue;
        }
        block.clear();
        let mut at_end = false;
        while block.len() / CHANNELS < want {
            match decoder.next_block(&mut block) {
                Ok(true) => {}
                Ok(false) => {
                    at_end = true;
                    break;
                }
                Err(e) => {
                    fail(e.to_string());
                    return;
                }
            }
        }
        let mut engine = lock(&shared.engine);
        if feeder.generation.load(Ordering::SeqCst) != generation
            || feeder.stop.load(Ordering::SeqCst)
        {
            continue;
        }
        if engine.push(id, &block).is_err() {
            return;
        }
        if at_end {
            let _ = engine.end_input(id);
            ended = true;
        }
    }
}

fn kind(k: TransitionKind) -> DjTransitionKind {
    match k {
        TransitionKind::Gapless => DjTransitionKind::Gapless,
        TransitionKind::Crossfade => DjTransitionKind::Crossfade,
        TransitionKind::BeatMatched => DjTransitionKind::BeatMatched,
    }
}

fn playback(detail: &str) -> TgdError {
    TgdError::Playback {
        detail: detail.to_owned(),
    }
}

fn engine_error(e: EngineError) -> TgdError {
    playback(&e.to_string())
}

/// The decoder's format hint from the Drive MIME type.
fn extension(mime_type: &str) -> Option<&'static str> {
    Some(match mime_type.to_ascii_lowercase().as_str() {
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => "wav",
        "audio/aiff" | "audio/x-aiff" => "aiff",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" | "audio/aac" => "m4a",
        _ => return None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::stream::tests::relay_over;

    const OUT_RATE: u32 = 48_000;
    /// One second of clicks at 44.1 kHz (crates/dj-engine/tests/fixtures). Not the FLAC: symphonia 0.6.1 loses the
    /// start of one under about 16 KB when it seeks back there.
    const CLICKS: &[u8] = include_bytes!("../../dj-engine/tests/fixtures/clicks.aiff");

    struct Urls;

    impl StreamUrls for Urls {
        fn stream_url(&self, file_id: String, fresh: bool) -> Result<String, TgdError> {
            Ok(format!("https://relay/{file_id}?fresh={fresh}"))
        }
    }

    fn item(id: u64, mix: bool) -> DjItem {
        DjItem {
            id,
            file_id: format!("file-{id}"),
            mime_type: "audio/aiff".into(),
            start_ms: 0,
            end_ms: None,
            bpm: None,
            grid_ms: None,
            mix,
        }
    }

    fn player() -> Arc<DjPlayer> {
        DjPlayer::with_http(OUT_RATE, Arc::new(Urls), relay_over(CLICKS.to_vec()))
    }

    /// Waits until the feeders have decoded what they can (the fixture is shorter than the engine's buffer).
    fn settle() {
        thread::sleep(Duration::from_millis(300));
    }

    /// Renders 10 ms at a time until `until` is among the events or `seconds` of output have passed.
    fn render_until(p: &DjPlayer, seconds: f64, until: &DjEvent) -> (Vec<DjEvent>, usize) {
        let (mut events, mut frames) = (Vec::new(), 0usize);
        let started = Instant::now();
        while (frames as f64) < seconds * f64::from(OUT_RATE)
            && started.elapsed() < Duration::from_secs(10)
        {
            assert_eq!(p.render(480).len(), 480 * CHANNELS * 4);
            frames += 480;
            events.extend(p.events());
            if events.contains(until) {
                break;
            }
        }
        (events, frames)
    }

    #[test]
    fn plays_two_items_gaplessly() {
        let p = player();
        p.play(item(1, true)).unwrap();
        // A set on either side follows gaplessly; neither item has a grid.
        assert_eq!(
            p.enqueue(item(2, false)).unwrap(),
            DjTransitionKind::Gapless
        );
        settle();
        let (events, frames) = render_until(&p, 3.0, &DjEvent::Ended { id: 2 });
        assert_eq!(
            events,
            vec![
                DjEvent::Started { id: 1 },
                DjEvent::Ended { id: 1 },
                DjEvent::Started { id: 2 },
                DjEvent::Ended { id: 2 },
            ]
        );
        // Two seconds of audio. A track that ends exactly on a chunk boundary reports it in the next chunk.
        assert!((96_000..=96_000 + 480).contains(&frames), "{frames}");
        assert!(
            lock(&p.shared.feeders).is_empty(),
            "feeders stop when their item ends"
        );
        assert_eq!(p.duration_ms(1), None, "forgotten once ended");
    }

    #[test]
    fn two_mixable_items_with_grids_beat_match() {
        let gridded = |id| DjItem {
            bpm: Some(120.0),
            grid_ms: Some(0.0),
            ..item(id, true)
        };
        let p = player();
        p.play(gridded(1)).unwrap();
        assert_eq!(
            p.enqueue(gridded(2)).unwrap(),
            DjTransitionKind::BeatMatched
        );
        // Without grids, the default crossfade is 0 s: gapless.
        p.play(item(3, true)).unwrap();
        assert_eq!(p.enqueue(item(4, true)).unwrap(), DjTransitionKind::Gapless);
    }

    #[test]
    fn the_queued_item_decides_whether_it_is_mixed() {
        let gridded = |id, mix| DjItem {
            bpm: Some(120.0),
            grid_ms: Some(0.0),
            ..item(id, mix)
        };
        let p = player();
        // Gig preview turned on while track 1 played: 1 was started without a mix.
        p.play(gridded(1, false)).unwrap();
        assert_eq!(
            p.enqueue(gridded(2, true)).unwrap(),
            DjTransitionKind::BeatMatched
        );
        assert_eq!(
            p.enqueue(gridded(3, false)).unwrap(),
            DjTransitionKind::Gapless
        );
    }

    #[test]
    fn an_end_set_while_playing_stops_the_item_there() {
        let p = player();
        p.play(item(1, false)).unwrap();
        p.enqueue(item(2, false)).unwrap();
        p.set_end(Some(500)).unwrap();
        settle();
        let (events, frames) = render_until(&p, 5.0, &DjEvent::Ended { id: 2 });
        assert!(events.contains(&DjEvent::Started { id: 2 }), "{events:?}");
        // Half of the first second, and the whole of the second one.
        assert!((72_000..=72_000 + 480).contains(&frames), "{frames}");
    }

    #[test]
    fn a_seek_is_taken_with_its_own_generation() {
        const SEEKS: u64 = 200_000;
        let feeder = Feeder {
            generation: AtomicU64::new(0),
            seek_to: Mutex::new(None),
            stop: AtomicBool::new(false),
        };
        thread::scope(|s| {
            // Each seek goes to the second that its generation has as a number.
            s.spawn(|| (1..=SEEKS).for_each(|n| feeder.restart_at(n as f64)));
            let mut generation = 0;
            while generation < SEEKS {
                let (now, seek_to) = feeder.take_seek();
                assert!(seek_to.is_none_or(|s| s == now as f64), "{seek_to:?}");
                generation = now;
            }
        });
    }

    #[test]
    fn a_seek_restarts_the_feed_where_it_lands() {
        let p = player();
        p.play(item(1, false)).unwrap();
        assert_eq!(p.duration_ms(1), Some(1000), "the file's own length");
        settle();
        let _ = render_until(&p, 0.2, &DjEvent::Ended { id: 1 });
        p.seek(600).unwrap();
        settle();
        let (events, frames) = render_until(&p, 2.0, &DjEvent::Ended { id: 1 });
        assert!(events.contains(&DjEvent::Ended { id: 1 }), "{events:?}");
        assert!(
            !events.iter().any(|e| matches!(e, DjEvent::Starved { .. })),
            "{events:?}"
        );
        // 0.4 s left after 600 ms.
        let left = 0.4 * f64::from(OUT_RATE);
        assert!((frames as f64 - left).abs() <= 480.0, "{frames}");
        assert_eq!(p.position_ms(1), None, "ended");
    }

    #[test]
    fn a_stream_that_cannot_open_is_an_error() {
        let relay = relay_over(CLICKS.to_vec());
        relay.expired.lock().unwrap().extend([
            "https://relay/file-1?fresh=false".to_owned(),
            "https://relay/file-1?fresh=true".to_owned(),
        ]);
        let p = DjPlayer::with_http(OUT_RATE, Arc::new(Urls), relay);
        assert!(matches!(
            p.play(item(1, false)),
            Err(TgdError::Playback { .. })
        ));
        assert_eq!(p.current(), None);
    }

    #[test]
    fn a_stream_without_a_connection_is_a_network_error() {
        struct NoConnection;
        impl Http for NoConnection {
            fn send(
                &self,
                _: crate::http::HttpRequest,
            ) -> Result<crate::http::HttpResponse, String> {
                Err("error sending request".to_owned())
            }
        }
        impl StreamUrls for NoConnection {
            fn stream_url(&self, _: String, _: bool) -> Result<String, TgdError> {
                Err(TgdError::Network {
                    detail: "dns error".to_owned(),
                })
            }
        }
        // With a ticket from before the connection went, and without one.
        for urls in [
            Arc::new(Urls) as Arc<dyn StreamUrls>,
            Arc::new(NoConnection),
        ] {
            let p = DjPlayer::with_http(OUT_RATE, urls, Arc::new(NoConnection));
            assert!(matches!(
                p.play(item(1, false)),
                Err(TgdError::Network { .. })
            ));
        }
    }

    /// A mono 8 kHz WAV of `seconds` alternating tones, as tests/e2e/fake-drive.mjs serves.
    fn tone_wav(seconds: u32) -> Vec<u8> {
        let rate = 8000u32;
        let samples = seconds * rate;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + samples * 2).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * 2).to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(samples * 2).to_le_bytes());
        for i in 0..samples {
            let f = if (i / rate).is_multiple_of(2) {
                440.0
            } else {
                660.0
            };
            let v = (f64::from(i) * f * std::f64::consts::TAU / f64::from(rate)).sin() * 6000.0;
            w.extend_from_slice(&(v as i16).to_le_bytes());
        }
        w
    }

    #[test]
    fn a_crossfade_between_files_at_a_low_rate_plays_out_without_a_panic() {
        // Found on the TV emulator: Gig Exit (120 BPM, no grid) crossfading into Gas Chamber (140 BPM, grid), both
        // 40 s mono 8 kHz WAVs from the fake Drive, panicked in render when the fade ended.
        let p = DjPlayer::with_http(OUT_RATE, Arc::new(Urls), relay_over(tone_wav(40)));
        let wav = |id: u64,
                   start_ms: u64,
                   end_ms: Option<u64>,
                   bpm: Option<f64>,
                   grid_ms: Option<f64>| DjItem {
            id,
            file_id: format!("file-{id}"),
            mime_type: "audio/wav".into(),
            start_ms,
            end_ms,
            bpm,
            grid_ms,
            mix: true,
        };
        p.play(wav(5, 0, None, Some(120.0), None)).unwrap();
        assert_eq!(
            p.enqueue(wav(6, 0, None, Some(140.0), Some(500.0)))
                .unwrap(),
            DjTransitionKind::Crossfade
        );
        settle();
        let (events, _) = render_until(&p, 70.0, &DjEvent::Ended { id: 6 });
        assert!(events.contains(&DjEvent::Started { id: 6 }), "{events:?}");
    }

    #[test]
    fn mime_types_map_to_decoder_hints() {
        assert_eq!(extension("audio/mpeg"), Some("mp3"));
        assert_eq!(extension("audio/x-m4a"), Some("m4a"));
        assert_eq!(extension("AUDIO/FLAC"), Some("flac"));
        assert_eq!(extension("application/octet-stream"), None);
    }
}
