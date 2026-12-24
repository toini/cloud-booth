//! `RemoteBridge`: connects the player to the room (ADR 20261018-63). Publishes
//! this tab's playback when it is the player, carries out commands from
//! controllers, pauses when another tab starts playing, and decides when this tab
//! should hold a connection at all (§2.1), because an open socket keeps a Cloud
//! Run instance billed.

use std::cell::RefCell;
use std::time::Duration;

use tgd_core::remote::{
    CommandResult, PlayerSnapshot, RemoteCommand, RemotePreview, RemoteTrack, command_kind,
};

use crate::browser;
use crate::services::player::{self, PlaybackState};
use crate::services::{auth, remote};

/// Republished this often while playing, as drift correction for controllers.
const HEARTBEAT_MS: f64 = 10_000.0;
const POLICY_INTERVAL: Duration = Duration::from_secs(5);

struct State {
    started: bool,
    evaluating: bool,
    visible: bool,
    hidden_since: f64,
    last_playing_at: f64,
    player_idle_ms: f64,
    controller_idle_ms: f64,
    seq: i64,
    published: bool,
    last_key: Option<String>,
    last_publish_at: f64,
    last_position: f64,
    last_playing: bool,
}

impl Default for State {
    fn default() -> Self {
        let now = browser::epoch_ms();
        Self {
            started: false,
            evaluating: false,
            visible: true,
            hidden_since: now,
            last_playing_at: now,
            player_idle_ms: 15.0 * 60_000.0,
            controller_idle_ms: 60_000.0,
            seq: 0,
            published: false,
            last_key: None,
            last_publish_at: 0.0,
            last_position: 0.0,
            last_playing: false,
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    crate::platform::check_ui_thread("remote_bridge");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Safe to call on every render; only the first call does anything.
pub async fn start() {
    if with(|s| std::mem::replace(&mut s.started, true)) {
        return;
    }
    remote::initialize();
    let visible = remote::watch_visibility(on_visibility_changed);
    let (player_ms, controller_ms) = remote::idle_timeouts();
    with(|s| {
        s.visible = visible;
        s.player_idle_ms = player_ms;
        s.controller_idle_ms = controller_ms;
    });
    crate::platform::spawn(async {
        loop {
            browser::sleep(POLICY_INTERVAL).await;
            evaluate().await;
        }
    });
    evaluate().await;
}

/// Called by the toggle, so switching on connects without waiting for a tick.
pub async fn evaluate_now() {
    evaluate().await;
}

fn on_visibility_changed(visible: bool) {
    with(|s| {
        s.visible = visible;
        if !visible {
            s.hidden_since = browser::epoch_ms();
        }
    });
    crate::platform::spawn(evaluate());
}

/// Something is loaded in this tab (here or on its TV): a player, not a controller.
fn loaded_here() -> bool {
    !player::is_remote() && player::current_file_id().is_some()
}

fn playing_here() -> bool {
    loaded_here()
        && matches!(
            player::state(),
            PlaybackState::Playing | PlaybackState::Loading
        )
}

/// Whether the state here can lag behind the player: a play right after a pause would find it still playing.
fn state_is_late() -> bool {
    cfg!(not(target_arch = "wasm32")) && !player::is_casting()
}

/// §2.1: a player stays connected while it plays, while it is visible, and for
/// 15 minutes after it last played; a controller while it is visible and for a
/// minute after.
fn want_connection() -> bool {
    let now = browser::epoch_ms();
    let loaded = loaded_here();
    let playing = playing_here();
    with(|s| {
        if loaded {
            playing || s.visible || now - s.last_playing_at < s.player_idle_ms
        } else {
            s.visible || now - s.hidden_since < s.controller_idle_ms
        }
    })
}

async fn evaluate() {
    if with(|s| std::mem::replace(&mut s.evaluating, true)) {
        return;
    }
    let want = remote::enabled() && want_connection();
    let up = remote::is_connected() || remote::is_reconnecting();
    // A token is needed to get a ticket, i.e. to connect, but not to stay
    // connected: a player whose token ran out stays visible, so the tablet can
    // say it needs a sign-in rather than lose it (§5.4).
    if want && !up {
        if auth::current_token().await.is_some() {
            remote::connect().await;
        }
    } else if !want && up {
        remote::disconnect();
        with(|s| {
            s.published = false;
            s.last_key = None;
        });
    }
    with(|s| s.evaluating = false);
}

/// The player's `Changed` event.
pub fn on_player_changed() {
    if !with(|s| s.started) {
        return;
    }
    if playing_here() {
        with(|s| s.last_playing_at = browser::epoch_ms());
    }
    if remote::is_connected() && !player::is_remote() {
        publish(false);
    }
}

/// A new connection (first join, or after Cloud Run's hourly cut) starts with an
/// empty room on the server's side: tell it everything again.
pub fn on_joined() {
    with(|s| {
        s.published = false;
        s.last_key = None;
    });
    publish(true);
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// Last press wins (§4.4): another tab started playing.
pub fn on_superseded() {
    if playing_here() {
        player::pause();
    }
}

fn publish(force: bool) {
    if player::is_remote() {
        return;
    }
    let snapshot = build();
    let published = with(|s| s.published);
    if snapshot.track.is_none() && !published {
        return; // nothing loaded, nothing said yet
    }
    let now = browser::epoch_ms();
    let playing = snapshot.state == "Playing";
    let key = format!(
        "{}|{}|{}|{}|{:?}|{}|{}|{:?}|{}|{:?}|{}",
        snapshot.track.as_ref().map_or("", |t| t.file_id.as_str()),
        snapshot.state,
        snapshot.continuous,
        snapshot.preview_active,
        snapshot.preview,
        snapshot.queue_position,
        snapshot.queue_count,
        snapshot.cast_device_name,
        snapshot.needs_sign_in,
        snapshot.track.as_ref().and_then(|t| t.title.clone()),
        snapshot.track.as_ref().map_or(0.0, |t| t.duration).round(),
    );
    let seq = with(|s| {
        let expected = s.last_position
            + if s.last_playing {
                (now - s.last_publish_at) / 1000.0
            } else {
                0.0
            };
        let due = force
            || s.last_key.as_deref() != Some(key.as_str())
            || (snapshot.position - expected).abs() > 2.0 // a seek, or drift
            || (playing && now - s.last_publish_at >= HEARTBEAT_MS);
        if !due {
            return None;
        }
        s.last_key = Some(key);
        s.last_publish_at = now;
        s.last_position = snapshot.position;
        s.last_playing = playing;
        s.published = snapshot.track.is_some();
        s.seq += 1;
        Some(s.seq)
    });
    if let Some(seq) = seq {
        remote::publish(&PlayerSnapshot { seq, ..snapshot });
    }
}

fn build() -> PlayerSnapshot {
    let file_id = player::current_file_id();
    let state = player::state();
    let state = if player::autoplay_blocked() && state == PlaybackState::Error {
        "Blocked".to_owned()
    } else {
        format!("{state:?}")
    };
    let track = file_id.map(|id| RemoteTrack {
        file_id: id,
        title: player::current_title(),
        playlist_uuid: player::current_file()
            .is_some()
            .then(player::queue_playlist_uuid)
            .flatten(),
        is_wav: player::current_is_wav(),
        duration: player::duration(),
    });
    let preview_active = player::preview_active();
    let preview = player::current_range()
        .filter(|_| preview_active)
        .map(|r| RemotePreview {
            start: r.start,
            end: r.end,
            note: r.note,
        });
    let me = remote::me();
    PlayerSnapshot {
        v: PlayerSnapshot::VERSION,
        seq: 0,
        // Overwritten by the hub with what this connection joined as.
        device_id: me.as_ref().map(|m| m.device_id.clone()).unwrap_or_default(),
        device_name: me.map(|m| m.name).unwrap_or_default(),
        track,
        state,
        position: player::current_time(),
        continuous: player::continuous_play(),
        preview_active,
        preview,
        queue_position: i32::try_from(player::queue_position()).unwrap_or(0),
        queue_count: i32::try_from(player::queue_count()).unwrap_or(0),
        cast_device_name: player::is_casting()
            .then(|| player::cast_device_name().unwrap_or_else(|| "TV".to_owned())),
        // The player's own verdict: playback stopped and only a click on that
        // device can sign it in again.
        needs_sign_in: player::needs_sign_in(),
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
/// Carries out a controller's command on this tab's playback.
pub async fn handle(command: RemoteCommand) -> CommandResult {
    let id = command.command_id.clone().unwrap_or_default();
    if !loaded_here() {
        return CommandResult::reject(id, "not-a-player");
    }
    match command.kind.as_deref() {
        // Pause and play are absolute: on Cast both are one toggle, so guard on
        // the state rather than flip it twice. Android's player is a service
        // whose state arrives late here, so there the command always goes on.
        Some(command_kind::PLAY) => {
            if state_is_late() || !playing_here() {
                player::resume().await;
            }
        }
        Some(command_kind::PAUSE) => {
            if state_is_late() || playing_here() {
                player::pause();
            }
        }
        Some(command_kind::SEEK) if command.seconds.is_some() => {
            player::seek(command.seconds.unwrap_or(0.0));
        }
        Some(kind @ (command_kind::NEXT | command_kind::PREVIOUS)) => {
            if !player::has_queue() {
                return CommandResult::reject(id, "no-queue");
            }
            if kind == command_kind::NEXT {
                player::next().await;
            } else {
                player::previous().await;
            }
        }
        Some(command_kind::REQUEST_SNAPSHOT) => {}
        _ => return CommandResult::reject(id, "unknown-command"),
    }
    publish(true);
    CommandResult::accept(id)
}
