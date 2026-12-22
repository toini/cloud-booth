//! The browser's Media Session: media keys, headset buttons, the lock screen and the system's "now playing" show and
//! control what this tab plays, through the DJ engine or `<audio>` alike (ADR 20261220-83 §4).
//!
//! Buttons go through [`player`], not to the audio output, so gig preview, the queue and a sign-in that is due work
//! as from the player bar. While casting or controlling another device this tab has no sound of its own, and it
//! gives the media keys up.

use std::cell::RefCell;

use js_sys::{Function, Reflect};
use wasm_bindgen::prelude::*;

use crate::js;
use crate::services::cast;
use crate::services::player::{self, PlaybackState};

// web-sys has these only behind `web_sys_unstable_apis`.
#[wasm_bindgen]
extern "C" {
    type MediaSession;
    #[wasm_bindgen(method, setter, js_name = metadata)]
    fn set_metadata(this: &MediaSession, value: &JsValue);
    #[wasm_bindgen(method, setter, js_name = playbackState)]
    fn set_playback_state(this: &MediaSession, value: &str);
    #[wasm_bindgen(method, catch, js_name = setActionHandler)]
    fn set_action_handler(
        this: &MediaSession,
        action: &str,
        handler: &JsValue,
    ) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = setPositionState)]
    fn set_position_state(this: &MediaSession, state: &JsValue) -> Result<(), JsValue>;

    type MediaMetadata;
    #[wasm_bindgen(constructor, catch)]
    fn new(init: &JsValue) -> Result<MediaMetadata, JsValue>;
}

/// What the system shows.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    title: String,
    artist: String,
    playing: bool,
    /// Whether Previous and Next lead anywhere.
    steps: bool,
    /// Whole seconds: position and duration, when known.
    at: Option<(u32, u32)>,
}

/// An action and what it does.
type Button = (&'static str, Closure<dyn FnMut(JsValue)>);

#[derive(Default)]
struct Session {
    /// The bound buttons, kept because JS calls them for as long as the page lives.
    handlers: Vec<Button>,
    shown: Option<Shown>,
}

thread_local! {
    static SESSION: RefCell<Session> = RefCell::new(Session::default());
}

/// Both ends or neither: a position past the end is refused by the browser.
fn position(time: f64, duration: f64) -> Option<(u32, u32)> {
    if !(duration.is_finite() && duration >= 1.0 && time.is_finite()) {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((time.clamp(0.0, duration) as u32, duration as u32))
}

fn wanted() -> Option<Shown> {
    if player::is_remote() || cast::is_connected() {
        return None;
    }
    player::current_file_id()?;
    let state = player::state();
    if state == PlaybackState::Idle {
        return None;
    }
    let artist = player::current_file().and_then(|f| f.track.as_ref()?.artist.clone());
    Some(Shown {
        title: player::current_title().unwrap_or_default(),
        artist: artist.unwrap_or_default(),
        playing: matches!(state, PlaybackState::Playing | PlaybackState::Loading),
        steps: player::has_queue(),
        at: position(player::current_time(), player::duration()),
    })
}

fn session() -> Option<MediaSession> {
    let navigator = web_sys::window()?.navigator();
    let session = Reflect::get(&navigator, &JsValue::from_str("mediaSession")).ok()?;
    (!session.is_undefined()).then(|| session.unchecked_into())
}

/// Brings the system's view up to date. Called on every player change, about once a second while playing.
pub fn on_player_changed() {
    let now = wanted();
    let before = SESSION.with(|s| std::mem::replace(&mut s.borrow_mut().shown, now.clone()));
    if before == now {
        return;
    }
    let Some(session) = session() else { return };
    let Some(now) = now else {
        session.set_metadata(&JsValue::NULL);
        session.set_playback_state("none");
        bind(&session, false, false);
        return;
    };
    if before
        .as_ref()
        .is_none_or(|b| (&b.title, &b.artist) != (&now.title, &now.artist))
    {
        let init = js::object(&[
            ("title", JsValue::from_str(&now.title)),
            ("artist", JsValue::from_str(&now.artist)),
        ]);
        if let Ok(metadata) = MediaMetadata::new(&init) {
            session.set_metadata(&metadata);
        }
    }
    if before.as_ref().is_none_or(|b| b.playing != now.playing) {
        session.set_playback_state(if now.playing { "playing" } else { "paused" });
    }
    if before.as_ref().is_none_or(|b| b.steps != now.steps) {
        bind(&session, true, now.steps);
    }
    if let Some((at, duration)) = now.at {
        let state = js::object(&[
            ("position", JsValue::from_f64(f64::from(at))),
            ("duration", JsValue::from_f64(f64::from(duration))),
        ]);
        let _ = session.set_position_state(&state);
    }
}

/// The buttons. No skip-by-seconds ones: iOS shows those in place of Previous and Next.
fn handlers() -> Vec<Button> {
    fn on(f: impl FnMut(JsValue) + 'static) -> Closure<dyn FnMut(JsValue)> {
        Closure::new(f)
    }
    vec![
        (
            "play",
            on(|_| wasm_bindgen_futures::spawn_local(player::resume())),
        ),
        ("pause", on(|_| player::pause())),
        (
            "seekto",
            on(|details| {
                let to = Reflect::get(&details, &JsValue::from_str("seekTime"));
                if let Some(seconds) = to.ok().and_then(|v| v.as_f64()) {
                    player::seek(seconds);
                }
            }),
        ),
        (
            "previoustrack",
            on(|_| wasm_bindgen_futures::spawn_local(player::previous())),
        ),
        (
            "nexttrack",
            on(|_| wasm_bindgen_futures::spawn_local(player::next())),
        ),
    ]
}

/// Binds or releases the buttons; the two that step only when there is somewhere to go.
fn bind(session: &MediaSession, on: bool, steps: bool) {
    SESSION.with(|s| {
        let mut s = s.borrow_mut();
        if s.handlers.is_empty() {
            s.handlers = handlers();
        }
        for (action, handler) in &s.handlers {
            let bound = on && (steps || !action.ends_with("track"));
            let handler = if bound {
                handler.as_ref().unchecked_ref::<Function>().into()
            } else {
                JsValue::NULL
            };
            // A browser that does not know an action refuses it; the others still bind.
            let _ = session.set_action_handler(action, &handler);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::position;

    #[test]
    fn a_position_needs_a_known_length_and_stays_within_it() {
        for (time, duration, want) in [
            (12.7, 240.2, Some((12, 240))),
            (250.0, 240.2, Some((240, 240))),
            (-1.0, 240.0, Some((0, 240))),
            (3.0, 0.0, None),
            (3.0, f64::INFINITY, None),
            (f64::NAN, 240.0, None),
        ] {
            assert_eq!(position(time, duration), want, "{time} of {duration}");
        }
    }
}
