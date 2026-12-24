//! The audio output under `PlayerService` (`player.rs`): what `player.js` does on the web, behind one API.
//!
//! - **Web**: `player.js` and its one `<audio>` element, unchanged (ADR 20261220-17 §3).
//! - **Android**: the Media3 `PlaybackService` in `android/media`, through `MediaBridge`, so playback goes on
//!   with the screen off and the lock screen, notification and TV remote control it. The bridge has no
//!   callbacks, so a poller reads its state four times a second and raises the same events `player.js`
//!   raises (`loading`, `playing`, `paused`, `ended`, `previewEnd`, `idle`, `error`, progress), and three of its own:
//!   `skipped` and `skippedBack`, when Next or Previous outside the app moved the service to another track, and `moved`,
//!   when that track was queued before this page started.
//!
//! Events are delivered synchronously, as `player.js`'s were through `DotNetRef`: the handler runs inside
//! the call that raised it (for example `stop()` reports `idle` before it returns).

/// What the output reports, as `player.js`'s `invokeMethodAsync` calls did.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// `OnProgress(currentTime, duration)`.
    Progress(f64, f64),
    /// `OnPlaybackStateChanged(state, fileId)`.
    State(String, Option<String>),
    /// `OnBufferChanged(state, fraction, nextReady, network)`. Android reports no download progress.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    Buffer(String, f64, bool, Option<String>),
}

/// What the output already plays when a page starts ([`adopt`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub id: String,
    pub title: String,
    pub position: f64,
    pub duration: f64,
}

/// One file `plan` names: what to download (web) or queue next (Android).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlanItem {
    pub id: String,
    pub bytes: Option<i64>,
    pub url: Option<String>,
    pub start: Option<f64>,
    /// The gig preview's end.
    pub end: Option<f64>,
    pub stream: bool,
    /// The tempo and the beatgrid's start in ms, for the DJ engine to mix by.
    pub bpm: Option<f64>,
    pub grid_ms: Option<f64>,
    /// The player moves on to this file by itself (continuous play or gig preview), so the output queues it.
    pub auto: bool,
    /// Beat-match or crossfade into it (gig preview) rather than follow gaplessly.
    pub mix: bool,
    /// For the system's media controls.
    pub title: String,
    pub artist: String,
}

/// The DJ engine's controls, over every track until they are changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mixer {
    /// Tenths of a percent from the track's own tempo.
    pub tempo: i32,
    /// Keep the pitch when the tempo changes.
    pub key_lock: bool,
    /// The bands in dB; [`Mixer::KILL_DB`] silences one.
    pub low: i32,
    pub mid: i32,
    pub high: i32,
}

impl Mixer {
    pub const KILL_DB: i32 = -24;
}

impl Default for Mixer {
    fn default() -> Self {
        Self {
            tempo: 0,
            key_lock: true,
            low: 0,
            mid: 0,
            high: 0,
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::*;

#[cfg(not(target_arch = "wasm32"))]
pub use native::*;

#[cfg(target_arch = "wasm32")]
mod web {
    use std::cell::RefCell;

    use wasm_bindgen::JsValue;

    use super::{Event, Mixer, PlanItem};
    use crate::js::{self, DotNetRef};

    thread_local! {
        static CALLBACKS: RefCell<Option<DotNetRef>> = const { RefCell::new(None) };
    }

    pub fn init(handler: impl Fn(Event) + 'static) {
        let callbacks = DotNetRef::new(move |name, args| match name {
            "OnProgress" => handler(Event::Progress(js::arg_f64(args, 0), js::arg_f64(args, 1))),
            "OnPlaybackStateChanged" => handler(Event::State(
                js::arg_string(args, 0).unwrap_or_default(),
                js::arg_string(args, 1),
            )),
            "OnBufferChanged" => handler(Event::Buffer(
                js::arg_string(args, 0).unwrap_or_default(),
                js::arg_f64(args, 1),
                js::arg_bool(args, 2),
                js::arg_string(args, 3),
            )),
            _ => {}
        });
        js::player_init(callbacks.value());
        crate::platform::check_ui_thread("audio");
        CALLBACKS.with(|c| *c.borrow_mut() = Some(callbacks));
    }

    /// The `<audio>` element, so the waveform attaches to it rather than loading a second copy.
    #[must_use]
    pub fn element() -> JsValue {
        js::player_element()
    }

    pub async fn play(
        file_id: &str,
        url: &str,
        start: Option<f64>,
        stop: Option<f64>,
        rebound: bool,
    ) {
        let _ = js::player_play(file_id, url, js::opt_f64(start), js::opt_f64(stop), rebound).await;
    }

    /// Only the Android service plays a track the page did not ask for.
    pub fn title() -> String {
        String::new()
    }

    /// Why the last playback failed. An `<audio>` element does not say.
    pub fn failure() -> Option<String> {
        None
    }

    /// The browser's audio ends with its page: there is never anything to join.
    #[allow(clippy::unused_async)]
    pub async fn adopt() -> Option<super::Playing> {
        None
    }

    pub fn cue(file_id: &str, url: &str, position: f64) {
        let _ = js::player_cue(file_id, url, position);
    }

    pub fn pause() {
        let _ = js::player_pause();
    }

    pub fn stop() {
        let _ = js::player_stop();
    }

    /// Continues after a sign-in from where a 401 stopped it; false when nothing was stalled.
    #[must_use]
    pub fn resume() -> bool {
        js::player_resume().unwrap_or(false)
    }

    pub fn seek(seconds: f64) {
        let _ = js::player_seek(seconds);
    }

    pub fn set_bounds(stop: Option<f64>) {
        let _ = js::player_set_bounds(js::opt_f64(stop));
    }

    fn item(i: &PlanItem) -> JsValue {
        #[allow(clippy::cast_precision_loss)]
        js::object(&[
            ("id", JsValue::from_str(&i.id)),
            (
                "bytes",
                i.bytes
                    .map_or(JsValue::NULL, |b| JsValue::from_f64(b as f64)),
            ),
            (
                "url",
                i.url.as_deref().map_or(JsValue::NULL, JsValue::from_str),
            ),
            ("start", js::opt_f64(i.start)),
            ("end", js::opt_f64(i.end)),
            ("stream", JsValue::from_bool(i.stream)),
            ("bpm", js::opt_f64(i.bpm)),
            ("gridMs", js::opt_f64(i.grid_ms)),
            ("auto", JsValue::from_bool(i.auto)),
            ("mix", JsValue::from_bool(i.mix)),
        ])
    }

    /// Which files to download whole, and what the DJ engine queues next.
    pub fn plan(current: &PlanItem, next: Option<&PlanItem>) {
        let next = next.map_or(JsValue::NULL, item);
        // Failing that, playback goes on streaming.
        let _ = js::player_plan(item(current), next);
    }

    pub fn set_mixer(m: &Mixer) {
        // The engine takes -60 dB or less as a kill.
        let band = |db: i32| {
            JsValue::from_f64(if db <= Mixer::KILL_DB {
                -60.0
            } else {
                db.into()
            })
        };
        js::player_set_mixer(&js::object(&[
            (
                "tempo",
                JsValue::from_f64(1.0 + f64::from(m.tempo) / 1000.0),
            ),
            ("keyLock", JsValue::from_bool(m.key_lock)),
            ("low", band(m.low)),
            ("mid", band(m.mid)),
            ("high", band(m.high)),
        ]));
    }

    /// The tempo the DJ engine plays at now, or `None` when something else plays.
    #[must_use]
    pub fn mixer_tempo() -> Option<f64> {
        js::player_mixer_tempo().as_f64()
    }

    /// The element's position, if there is an element.
    #[must_use]
    pub fn position() -> Option<f64> {
        let p = js::player_position();
        js_sys::Reflect::get(&p, &JsValue::from_str("current"))
            .ok()
            .and_then(|v| v.as_f64())
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use super::{Event, Mixer, PlanItem, Playing};

    /// How often the poller reads the service's state.
    const POLL: Duration = Duration::from_millis(250);

    /// How long a starting page waits for the bridge to reach the service: 5 s.
    const CONNECT_POLLS: usize = 20;

    type Handler = Rc<dyn Fn(Event)>;

    /// The file that follows another one in the service's queue. player.rs names it before it plays the first, and
    /// `play_files` empties the queue, so it is kept with the file it follows and sent again after each start.
    struct Queued {
        after: String,
        /// Its `waits`: only Next (a headset, the lock screen, the TV remote) goes on to it.
        item: service::QueueItem,
    }

    #[derive(Default)]
    struct Out {
        handler: Option<Handler>,
        /// The file the app asked for, as `player.js`'s `currentId`.
        current: Option<String>,
        /// The preview's end bound, in seconds; the service stops there by itself.
        end_at: Option<f64>,
        next: Option<Queued>,
        /// The file the service moved on from by itself, still in its queue: Previous goes back to it.
        previous: Option<String>,
        /// The state last reported, so each change is reported once.
        reported: String,
        last_whole_second: i64,
        polling: bool,
        /// The service has been on `current`: if it is elsewhere now, it moved by itself. Until then it may still be on
        /// the track before, which says nothing.
        reached: bool,
        /// `current` was taken over from the service, and player.rs has not called `play` for it yet.
        adopted: bool,
        /// `current` went to the service before its row was here, so without the tempo and beatgrid a mix needs.
        without_grid: bool,
    }

    thread_local! {
        static OUT: RefCell<Out> = RefCell::new(Out::default());
    }

    fn with<R>(f: impl FnOnce(&mut Out) -> R) -> R {
        crate::platform::check_ui_thread("audio");
        OUT.with(|o| f(&mut o.borrow_mut()))
    }

    /// Raises an event outside any borrow: the handler calls back in.
    fn raise(event: Event) {
        if let Some(h) = with(|o| o.handler.clone()) {
            h(event);
        }
    }

    fn report(state: &str) {
        let id = with(|o| {
            o.reported = state.to_owned();
            o.current.clone()
        });
        raise(Event::State(state.to_owned(), id));
    }

    pub fn init(handler: impl Fn(Event) + 'static) {
        with(|o| o.handler = Some(Rc::new(handler)));
        ensure_polling();
    }

    fn ensure_polling() {
        if with(|o| std::mem::replace(&mut o.polling, true)) {
            return;
        }
        crate::platform::spawn(async {
            loop {
                crate::platform::sleep(POLL).await;
                poll();
            }
        });
    }

    #[cfg(target_os = "android")]
    mod service {
        pub use crate::android::bridge::{
            QueueItem, pause, play_files, player_state, resume, seek, set_end, set_next, stop,
        };
    }

    /// The host has no player: the same calls, answering "nothing plays".
    #[cfg(not(target_os = "android"))]
    mod service {
        #[derive(Default)]
        pub struct PlayerState {
            pub connected: bool,
            pub title: String,
            pub media_id: String,
            pub playing: bool,
            pub buffering: bool,
            pub ended: bool,
            pub idle: bool,
            pub position_ms: i64,
            pub duration_ms: i64,
            pub error: String,
        }
        #[allow(dead_code)]
        #[derive(Clone)]
        pub struct QueueItem {
            pub id: String,
            pub preview: Option<String>,
            pub title: String,
            pub artist: String,
            pub waits: bool,
            pub start_ms: Option<i64>,
            pub end_ms: Option<i64>,
            pub bpm: Option<f64>,
            pub grid_ms: Option<f64>,
            pub mix: bool,
        }
        pub fn player_state() -> PlayerState {
            PlayerState {
                connected: true,
                idle: true,
                ..PlayerState::default()
            }
        }
        pub fn play_files(_: &[QueueItem], _: usize, _: i64, _: bool) {}
        pub fn set_next(_: &[QueueItem]) {}
        pub fn set_end(_: &str, _: Option<i64>) {}
        pub fn pause() {}
        pub fn resume() {}
        pub fn stop() {}
        pub fn seek(_: i64) {}
    }

    const FILE_PREFIX: &str = "file|";
    const PREVIEW_PATH: &str = "/api/proxy/discover/";

    fn file_of(media_id: &str) -> Option<&str> {
        media_id
            .strip_prefix(FILE_PREFIX)
            .filter(|id| !id.is_empty())
    }

    #[allow(clippy::cast_precision_loss)]
    fn seconds(ms: i64) -> f64 {
        ms as f64 / 1000.0
    }

    #[allow(clippy::cast_possible_truncation)]
    fn millis(seconds: f64) -> i64 {
        (seconds.max(0.0) * 1000.0).round() as i64
    }

    /// A track the service moved on to is past its start already, give or take the rounding: no seek is needed.
    fn starts_there(position_ms: i64, start: f64) -> bool {
        position_ms + 500 >= millis(start)
    }

    /// The server's route for a store preview, which the service resolves itself; a Drive file needs only its id.
    fn preview_of(url: &str) -> Option<String> {
        url.starts_with(PREVIEW_PATH).then(|| url.to_owned())
    }

    /// The title and artist the system shows, from what the player has loaded.
    fn describe(file_id: &str, url: &str) -> service::QueueItem {
        use crate::services::player;
        let file = player::current_file().filter(|f| f.drive_file_id == file_id);
        let track = file.as_ref().and_then(|f| f.track.clone());
        let (bpm, grid_ms) = player::grid_of(track.as_ref());
        service::QueueItem {
            id: file_id.to_owned(),
            preview: preview_of(url),
            title: player::current_title()
                .or_else(|| track.as_ref().and_then(|t| t.title.clone()))
                .unwrap_or_else(|| "Cloud Booth".to_owned()),
            artist: track
                .and_then(|t| t.artist)
                .or_else(player::current_artist)
                .unwrap_or_default(),
            waits: false,
            start_ms: None,
            end_ms: with(|o| o.end_at).map(millis),
            bpm,
            grid_ms,
            mix: false,
        }
    }

    /// One read of the service, turned into `player.js`'s events.
    fn poll() {
        let state = service::player_state();
        let file = file_of(&state.media_id).map(str::to_owned);
        let (current, reached, next, previous) = with(|o| {
            (
                o.current.clone(),
                o.reached,
                o.next
                    .as_ref()
                    .filter(|n| Some(&n.after) == o.current.as_ref())
                    .map(|n| (n.item.id.clone(), n.item.waits)),
                o.previous.clone(),
            )
        });
        let Some(current) = current else {
            return;
        };

        // The service moved by itself (the screen may have been off): the track ended, or Next or Previous was
        // pressed outside the app.
        if file.as_deref() != Some(current.as_str()) {
            if !reached {
                return;
            }
            let moved = if file.is_some() && file == previous {
                with(|o| {
                    o.next = None;
                    o.previous = None;
                });
                Some("skippedBack")
            } else if let Some(next) = next.filter(|(id, _)| Some(id) == file.as_ref()) {
                with(|o| {
                    o.next = None;
                    o.previous = Some(current.clone());
                });
                Some(if next.1 { "skipped" } else { "ended" })
            } else if file.is_some() {
                // To a track queued before this page started: it shows what the service says.
                with(|o| o.current.clone_from(&file));
                report("moved");
                return;
            } else {
                None
            };
            if let Some(event) = moved {
                report(event);
                // player.rs advanced to the same file: `play` found it already playing. Else adopt it.
                if with(|o| o.current.as_deref() != file.as_deref()) {
                    with(|o| {
                        o.current.clone_from(&file);
                        o.reached = true;
                        o.adopted = true;
                    });
                    report("loading");
                }
            }
            return;
        }
        with(|o| o.reached = true);

        let time = seconds(state.position_ms);
        let duration = seconds(state.duration_ms);
        #[allow(clippy::cast_possible_truncation)]
        let whole = time.floor() as i64;
        if with(|o| std::mem::replace(&mut o.last_whole_second, whole)) != whole {
            raise(Event::Progress(time, duration));
        }

        let now = if !state.error.is_empty() {
            "error"
        } else if state.ended {
            "ended"
        } else if state.buffering {
            "loading"
        } else if state.playing {
            "playing"
        } else if state.idle {
            return;
        } else {
            "paused"
        };
        if with(|o| o.reported != now) {
            if now == "error" {
                crate::browser::log(&format!("[player] the service failed: {}", state.error));
            }
            report(now);
        }
    }

    fn start_file(file_id: &str, url: &str, at: f64) {
        let item = describe(file_id, url);
        with(|o| {
            o.reached = false;
            o.without_grid = item.bpm.is_none();
        });
        service::play_files(&[item], 0, millis(at), true);
        send_next();
    }

    /// Tells the service what follows the current file, or that nothing does.
    fn send_next() {
        let next = with(|o| {
            o.next
                .as_ref()
                .filter(|n| Some(&n.after) == o.current.as_ref())
                .map(|n| n.item.clone())
        });
        service::set_next(next.as_slice());
    }

    pub async fn play(
        file_id: &str,
        url: &str,
        start: Option<f64>,
        stop: Option<f64>,
        rebound: bool,
    ) {
        ensure_polling();
        let state = service::player_state();
        let playing_file = file_of(&state.media_id).map(str::to_owned);
        let same = with(|o| o.current.as_deref() == Some(file_id));
        // player.rs following the service to a track it moved on to by itself, not a second press on the same row:
        // the track plays on from where it is.
        let followed = with(|o| std::mem::take(&mut o.adopted)) && same;
        if !same {
            with(|o| {
                o.current = Some(file_id.to_owned());
                o.end_at = stop;
                if playing_file.as_deref() != Some(file_id) {
                    o.previous = None;
                }
                o.last_whole_second = -1;
            });
            if playing_file.as_deref() == Some(file_id) {
                with(|o| o.without_grid = false);
                // Already there: the service moved on to it by itself.
                with(|o| o.reached = true);
                if let Some(start) = start.filter(|s| !starts_there(state.position_ms, *s)) {
                    service::seek(millis(start));
                }
                service::set_end(file_id, stop.map(millis));
                service::resume();
                send_next();
            } else {
                report("loading");
                start_file(file_id, url, start.unwrap_or(0.0));
            }
            return;
        }
        if rebound {
            with(|o| o.end_at = stop);
            // A restored track starts a preview set: load it again, now that its tempo is known.
            if with(|o| o.without_grid) && describe(file_id, url).bpm.is_some() {
                start_file(
                    file_id,
                    url,
                    start.unwrap_or_else(|| seconds(state.position_ms)),
                );
                return;
            }
            if let Some(start) = start
                && !(followed && starts_there(state.position_ms, start))
            {
                service::seek(millis(start));
            }
            service::set_end(file_id, stop.map(millis));
        }
        if state.idle || playing_file.as_deref() != Some(file_id) {
            let at = start.unwrap_or_else(|| seconds(state.position_ms));
            start_file(file_id, url, at);
        } else {
            service::resume();
        }
    }

    /// Why the last playback failed, in the service's words (they name no address or token).
    pub fn failure() -> Option<String> {
        Some(service::player_state().error).filter(|e| !e.is_empty())
    }

    /// The playing track's title, as the service has it.
    pub fn title() -> String {
        service::player_state().title
    }

    /// What the service is already playing: it runs on without the app, so a page that starts joins it
    /// instead of loading its remembered track over it. `None` when nothing plays.
    pub async fn adopt() -> Option<Playing> {
        let mut state = service::player_state();
        for _ in 0..CONNECT_POLLS {
            if state.connected {
                break;
            }
            crate::platform::sleep(POLL).await;
            state = service::player_state();
        }
        let id = file_of(&state.media_id)?.to_owned();
        if !state.playing && !state.buffering {
            return None;
        }
        ensure_polling();
        with(|o| {
            o.current = Some(id.clone());
            o.end_at = None;
            o.next = None;
            o.previous = None;
            o.reached = true;
            o.reported.clear();
            o.last_whole_second = -1;
        });
        Some(Playing {
            id,
            title: state.title,
            position: seconds(state.position_ms),
            duration: seconds(state.duration_ms),
        })
    }

    pub fn cue(file_id: &str, url: &str, position: f64) {
        ensure_polling();
        with(|o| {
            o.current = Some(file_id.to_owned());
            o.end_at = None;
            o.next = None;
            o.previous = None;
            o.reached = false;
            o.last_whole_second = -1;
        });
        let item = describe(file_id, url);
        with(|o| o.without_grid = item.bpm.is_none());
        service::play_files(&[item], 0, millis(position), false);
    }

    pub fn pause() {
        service::pause();
    }

    pub fn stop() {
        with(|o| {
            o.current = None;
            o.end_at = None;
            o.next = None;
            o.previous = None;
        });
        service::stop();
        report("idle");
    }

    /// Nothing stalls on a token here: the service renews its own tickets.
    #[must_use]
    pub fn resume() -> bool {
        false
    }

    pub fn seek(seconds: f64) {
        if seconds.is_finite() {
            service::seek(millis(seconds));
        }
    }

    pub fn set_bounds(stop: Option<f64>) {
        let current = with(|o| {
            o.end_at = stop;
            o.current.clone()
        });
        if let Some(id) = current {
            service::set_end(&id, stop.map(millis));
        }
    }

    /// The Media3 service plays through the DJ engine, but takes no tempo or EQ from the app yet.
    pub fn set_mixer(_: &Mixer) {}

    /// Always `None`: the app shows no tempo and EQ controls.
    #[must_use]
    pub fn mixer_tempo() -> Option<f64> {
        None
    }

    /// Queues `next` after the current file in the service, so Next works from a headset or the lock screen. Playback
    /// goes on to it by itself, also with the screen off, only when the app would advance (`auto`: continuous play or
    /// gig preview); else the service stops before it.
    pub fn plan(current: &PlanItem, next: Option<&PlanItem>) {
        let next = next.and_then(|n| {
            let preview = n.url.as_deref().and_then(preview_of);
            (!n.stream || preview.is_some()).then_some((preview, n))
        });
        let next = next.map(|(preview, n)| Queued {
            after: current.id.clone(),
            item: service::QueueItem {
                id: n.id.clone(),
                preview,
                title: n.title.clone(),
                artist: n.artist.clone(),
                waits: !n.auto,
                start_ms: n.start.map(millis),
                end_ms: n.end.map(millis),
                bpm: n.bpm,
                grid_ms: n.grid_ms,
                mix: n.mix,
            },
        });
        let key = |q: &Queued| {
            let i = &q.item;
            (
                q.after.clone(),
                i.id.clone(),
                i.waits,
                i.start_ms,
                i.end_ms,
                i.mix,
            )
        };
        let playing = with(|o| {
            let changed = o.next.as_ref().map(key) != next.as_ref().map(key);
            o.next = next;
            changed && o.current.as_deref() == Some(current.id.as_str())
        });
        // Else `play` sends it, once the file it follows starts.
        if playing {
            send_next();
        }
    }

    #[must_use]
    pub fn position() -> Option<f64> {
        let state = service::player_state();
        let current = with(|o| o.current.clone())?;
        (file_of(&state.media_id) == Some(current.as_str())).then(|| seconds(state.position_ms))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_store_preview_brings_its_address() {
            let url = "/api/proxy/discover/bandcamp/1?release=https%3A%2F%2Fa.bandcamp.com";
            assert_eq!(preview_of(url).as_deref(), Some(url));
            assert_eq!(preview_of("/api/proxy/drive/abc"), None);
        }

        #[test]
        fn media_ids_name_files() {
            assert_eq!(file_of("file|abc"), Some("abc"));
            assert_eq!(file_of("file|"), None);
            assert_eq!(file_of("entry|u|3"), None);
        }

        #[test]
        fn seconds_and_millis() {
            assert_eq!(millis(1.2345), 1235);
            assert_eq!(millis(-3.0), 0);
            assert!(starts_there(7618, 7.619));
            assert!(!starts_there(0, 7.619));
            assert!((seconds(1500) - 1.5).abs() < f64::EPSILON);
        }
    }
}
