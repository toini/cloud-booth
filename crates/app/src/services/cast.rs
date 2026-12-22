//! `CastService`: playback on a Cast device, through `cast.js` (the Cast Web
//! Sender SDK only exists in JS). Shaped like the player so the player can route
//! to it; the difference that matters is that the device, not this browser,
//! fetches the audio. Its URL carries a cast ticket, never the Google token
//! (ADR 20261025-71).
//!
//! `cast.js` reports through `OnCastChanged`/`OnCastFailed`, synchronously and
//! sometimes from inside a call into it, so no borrow of the state is held across
//! any JS call or any call into the player.

use std::cell::RefCell;

use serde::Deserialize;
use tgd_core::models::FileEntry;

use crate::browser;
use crate::js::{self, DotNetRef};
use crate::notify;
use crate::services::player::PlaybackState;
use crate::services::{auth, errors, player};

/// A token (or ticket) this close to expiry is replaced before the device notices.
const REFRESH_LEAD_MS: f64 = 5.0 * 60.0 * 1000.0;
/// The current token is pushed to the server this often even when nothing
/// changed: the server holds tokens in memory only, so this restores the grant
/// after a restart before the device's buffer runs out.
const HEARTBEAT_MS: f64 = 60.0 * 1000.0;
/// After a renewal the server could not take, wait this long before the next try.
const RETRY_AFTER_MS: f64 = 10.0 * 1000.0;

/// What `cast.js` reports after every visible change on the device.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CastSnapshot {
    available: bool,
    connected: bool,
    device_name: Option<String>,
    state: Option<String>,
    file_id: Option<String>,
    current_time: f64,
    duration: f64,
    idle_reason: Option<String>,
}

/// What `cast.js` reports after asking the server for a media ticket.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TicketResponse {
    status: u16,
    ticket: Option<String>,
    renew_key: Option<String>,
    expires_at: f64,
}

#[derive(Clone)]
struct Current {
    file_id: String,
    content_type: String,
    title: String,
    artist: String,
}

#[derive(Clone)]
struct Ticket {
    value: String,
    renew_key: String,
    /// Unix milliseconds.
    expires_at: f64,
}

struct State {
    initialized: bool,
    available: bool,
    connected: bool,
    device_name: Option<String>,
    current_file_id: Option<String>,
    state: PlaybackState,
    current_time: f64,
    duration: f64,
    /// What is on the device, so a ticket that runs out can re-issue the same
    /// request with a fresh URL.
    current: Option<Current>,
    refreshing: bool,
    refresh_declined: bool,
    /// The ticket in the URL the device holds.
    ticket: Option<Ticket>,
    /// The token the server holds for that ticket.
    sent_token: Option<String>,
    last_pushed: f64,
    next_attempt: f64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            initialized: false,
            available: false,
            connected: false,
            device_name: None,
            current_file_id: None,
            state: PlaybackState::Idle,
            current_time: 0.0,
            duration: 0.0,
            current: None,
            refreshing: false,
            refresh_declined: false,
            ticket: None,
            sent_token: None,
            last_pushed: 0.0,
            next_attempt: 0.0,
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static CALLBACKS: RefCell<Option<DotNetRef>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    crate::platform::check_ui_thread("cast");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/* ---------- what the UI and the player read ---------- */

#[must_use]
pub fn is_available() -> bool {
    with(|s| s.available)
}

#[must_use]
pub fn is_connected() -> bool {
    with(|s| s.connected)
}

#[must_use]
pub fn device_name() -> Option<String> {
    with(|s| s.device_name.clone())
}

#[must_use]
pub fn current_file_id() -> Option<String> {
    with(|s| s.current_file_id.clone())
}

#[must_use]
pub fn current_title() -> Option<String> {
    with(|s| s.current.as_ref().map(|c| c.title.clone()))
}

#[must_use]
pub fn state() -> PlaybackState {
    with(|s| s.state)
}

#[must_use]
pub fn current_time() -> f64 {
    with(|s| s.current_time)
}

#[must_use]
pub fn duration() -> f64 {
    with(|s| s.duration)
}

/* ---------- cast.js ---------- */

/// Loads `cast.js` without waiting for a click, so a running session is
/// rejoined on a reload (`autoJoinPolicy` only applies once `setOptions` ran).
pub fn ensure_initialized() {
    if with(|s| std::mem::replace(&mut s.initialized, true)) {
        return;
    }
    let callbacks = DotNetRef::new(|name, args| match name {
        "OnCastChanged" => {
            let snapshot = js::from_js::<CastSnapshot>(&args.get(0)).unwrap_or_default();
            on_cast_changed(&snapshot);
        }
        "OnCastFailed" => {
            on_cast_failed(&js::arg_string(args, 0).unwrap_or_else(|| "unknown".to_owned()));
        }
        _ => {}
    });
    let value = callbacks.value().clone();
    crate::platform::check_ui_thread("cast");
    CALLBACKS.with(|c| *c.borrow_mut() = Some(callbacks));
    if let Err(e) = js::cast_init(&value) {
        errors::report(
            "Could not load the Cast sender",
            Some(browser::js_error_text(&e)),
        );
    }
}

pub async fn connect() {
    ensure_initialized();
    let _ = js::cast_connect().await;
}

pub fn disconnect() {
    if !with(|s| s.initialized) {
        return;
    }
    with(|s| s.current = None);
    revoke_ticket();
    let _ = js::cast_disconnect();
}

/// Always loads, even the file already on the device, starting at `start_time`:
/// gig preview and auto-advance both need a fresh LOAD.
pub async fn load(file: &FileEntry, token: &str, start_time: f64) {
    ensure_initialized();
    with(|s| {
        s.current_file_id = Some(file.drive_file_id.clone());
        s.state = PlaybackState::Loading;
        s.refresh_declined = false;
        s.current = Some(current_of(file));
    });
    changed();
    send_load(token, start_time).await;
}

/// Pressing the track already on the device toggles it rather than reloading
/// it from the start.
pub async fn toggle(file: &FileEntry, token: &str) {
    ensure_initialized();
    let on_device = with(|s| {
        s.current_file_id.as_deref() == Some(file.drive_file_id.as_str())
            && !matches!(s.state, PlaybackState::Idle | PlaybackState::Error)
    });
    if on_device {
        let _ = js::cast_play_or_pause();
        return;
    }
    load(file, token, 0.0).await;
}

pub fn play_or_pause() {
    if with(|s| s.initialized) {
        let _ = js::cast_play_or_pause();
    }
}

pub fn stop() {
    if !with(|s| s.initialized) {
        return;
    }
    with(|s| s.current = None);
    revoke_ticket();
    let _ = js::cast_stop();
}

pub fn seek(seconds: f64) {
    if with(|s| s.initialized) {
        let _ = js::cast_seek(seconds);
    }
}

fn current_of(file: &FileEntry) -> Current {
    let track = file.track.as_ref();
    Current {
        file_id: file.drive_file_id.clone(),
        // Cast needs a content type and Drive reports the real one; the
        // fallback matters only for a track Drive did not type.
        content_type: if file.drive_file_mime_type.trim().is_empty() {
            "audio/wav".to_owned()
        } else {
            file.drive_file_mime_type.clone()
        },
        title: track
            .and_then(|t| t.title.clone())
            .unwrap_or_else(|| file.drive_file_name.clone()),
        artist: track.and_then(|t| t.artist.clone()).unwrap_or_default(),
    }
}

/// `DriveAudio.CastUrlFor`: absolute, because the device fetches it itself.
fn cast_url_for(file_id: &str, ticket: &str) -> String {
    let origin = browser::window()
        .and_then(|w| w.location().origin().ok())
        .unwrap_or_default();
    format!(
        "{origin}/api/proxy/cast/{}?ticket={}",
        browser::escape_data(file_id),
        browser::escape_data(ticket)
    )
}

async fn token_expires_at() -> Option<f64> {
    js::call_window("authTokenExpiresAt", &[])
        .await
        .ok()
        .and_then(|v| v.as_f64())
}

/// Trades the token for a ticket scoped to this file, then hands the device a
/// URL with only the ticket in it. The one previous ticket is revoked.
async fn send_load(token: &str, start_time: f64) {
    let Some(current) = with(|s| s.current.clone()) else {
        return;
    };
    revoke_ticket();
    let expires = js::opt_f64(token_expires_at().await);
    let minted = js::cast_mint_ticket(&current.file_id, token, expires)
        .await
        .ok()
        .and_then(|v| js::from_js::<TicketResponse>(&v))
        .unwrap_or_default();
    let (Some(ticket), Some(renew_key)) = (
        minted.ticket.filter(|t| !t.is_empty()),
        minted.renew_key.filter(|k| !k.is_empty()),
    ) else {
        on_cast_failed(&if minted.status == 0 {
            "The server could not be reached for a Cast ticket".to_owned()
        } else {
            format!("The server refused a Cast ticket (HTTP {})", minted.status)
        });
        return;
    };
    let url = cast_url_for(&current.file_id, &ticket);
    with(|s| {
        s.ticket = Some(Ticket {
            value: ticket,
            renew_key,
            expires_at: minted.expires_at,
        });
        s.sent_token = Some(token.to_owned());
        s.last_pushed = browser::epoch_ms();
    });
    let _ = js::cast_load(
        &current.file_id,
        &url,
        &current.content_type,
        &current.title,
        &current.artist,
        start_time,
    )
    .await;
}

fn revoke_ticket() {
    let Some(t) = with(|s| s.ticket.take()) else {
        return;
    };
    // Best effort: it dies with its token anyway.
    let _ = js::cast_revoke_ticket(&t.value, &t.renew_key);
}

/* ---------- cast.js callbacks ---------- */

fn on_cast_changed(snapshot: &CastSnapshot) {
    let (was_available, was_connected, previous_state, previous_file, now_state, now_connected) =
        with(|s| {
            let was = (s.available, s.connected, s.state, s.current_file_id.clone());
            s.available = snapshot.available;
            s.connected = snapshot.connected;
            s.device_name.clone_from(&snapshot.device_name);
            s.current_time = snapshot.current_time;
            s.duration = snapshot.duration;
            s.state = match snapshot.state.as_deref() {
                Some("PLAYING") => PlaybackState::Playing,
                Some("PAUSED") => PlaybackState::Paused,
                Some("BUFFERING") => PlaybackState::Loading,
                // IDLE arrives both before the first byte and after the file
                // ends, so it must not demote a load that has not started yet.
                _ if was.2 == PlaybackState::Loading => PlaybackState::Loading,
                _ => PlaybackState::Idle,
            };
            s.current_file_id = if s.state == PlaybackState::Idle {
                None
            } else {
                snapshot.file_id.clone().or_else(|| was.3.clone())
            };
            // Idle means nothing is on the device: the casting bar must stop
            // showing the track that just finished.
            if s.state == PlaybackState::Idle {
                s.current = None;
            }
            (was.0, was.1, was.2, was.3, s.state, s.connected)
        });

    // FINISHED is the receiver's own word for it. A receiver that reports no
    // reason still counts if it went idle at the very end.
    let finished = previous_state == PlaybackState::Playing
        && now_state == PlaybackState::Idle
        && (snapshot.idle_reason.as_deref() == Some("FINISHED")
            || (snapshot.idle_reason.is_none()
                && snapshot.duration > 0.0
                && snapshot.current_time >= snapshot.duration - 1.5));

    if now_state == PlaybackState::Idle {
        revoke_ticket();
    }
    if now_connected && now_state == PlaybackState::Playing {
        crate::platform::spawn(keep_ticket_alive());
    }

    // Everything but the position is a state change; the position alone is a
    // tick, and only the casting bar and the player bar care about those.
    let state_changed = was_available != snapshot.available
        || was_connected != now_connected
        || previous_state != now_state
        || previous_file != current_file_id();
    if state_changed {
        changed();
    } else {
        notify::cast_changed();
        player::on_cast_progress();
    }
    if finished {
        player::on_cast_finished();
    }
}

fn on_cast_failed(detail: &str) {
    with(|s| s.state = PlaybackState::Error);
    errors::report("Casting failed", Some(detail.to_owned()));
    changed();
}

fn changed() {
    notify::cast_changed();
    player::on_cast_changed();
}

/// The device's URL carries a ticket; the Google token behind it lives ~1 h on
/// the server, while a recorded set can run for hours. Keeps the server's copy
/// current so the device never notices: a token renewed elsewhere is pushed, one
/// about to expire is renewed here and pushed, and otherwise the current token is
/// pushed once a heartbeat. Only a ticket at its cap, or one the server no longer
/// accepts, needs a new URL: then the load is re-issued at the current position.
async fn keep_ticket_alive() {
    let go = with(|s| {
        if s.refreshing
            || s.current.is_none()
            || s.ticket.is_none()
            || !s.initialized
            || browser::epoch_ms() < s.next_attempt
        {
            return false;
        }
        s.refreshing = true;
        true
    });
    if !go {
        return;
    }
    keep_ticket_alive_inner().await;
    with(|s| s.refreshing = false);
}

async fn keep_ticket_alive_inner() {
    let now = browser::epoch_ms();
    let stored = auth::current_token().await;

    let (ticket_expiring, sent) = with(|s| {
        (
            s.ticket
                .as_ref()
                .is_some_and(|t| t.expires_at - now < REFRESH_LEAD_MS),
            s.sent_token.clone(),
        )
    });
    if ticket_expiring {
        reload_with_new_ticket(stored.or(sent)).await;
        return;
    }

    let mut push = None;
    if let Some(stored) = stored.as_ref().filter(|t| Some(*t) != sent.as_ref()) {
        // Renewed already: hand the server the new token rather than asking
        // Google for a third one.
        push = Some(stored.clone());
    } else if expires_within_lead().await && !with(|s| s.refresh_declined) {
        match auth::refresh_token().await {
            None => {
                // Declined once means declined for this session; retrying every
                // second would bury the page in identical errors.
                with(|s| s.refresh_declined = true);
                errors::report(
                    "Casting will stop when the Google token expires",
                    Some(
                        "Silent token refresh was refused. Sign in again to keep playing on the TV."
                            .to_owned(),
                    ),
                );
            }
            Some(renewed) => push = Some(renewed),
        }
    }

    if push.is_none() && now - with(|s| s.last_pushed) >= HEARTBEAT_MS {
        push = stored.or(sent);
    }
    let (Some(push), Some(current)) = (push, with(|s| s.ticket.clone())) else {
        return;
    };

    let expires = js::opt_f64(token_expires_at().await);
    let status = js::cast_renew_ticket(&current.value, &current.renew_key, &push, expires)
        .await
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    match status as u16 {
        204 => with(|s| {
            s.sent_token = Some(push);
            s.last_pushed = browser::epoch_ms();
        }),
        // Past its cap, or signed with a key the server no longer has: the
        // device's URL is dead, so give it a new one.
        410 | 403 => reload_with_new_ticket(Some(push)).await,
        // Unreachable or failing: the device still has its buffer. Try again shortly.
        _ => with(|s| s.next_attempt = browser::epoch_ms() + RETRY_AFTER_MS),
    }
}

async fn expires_within_lead() -> bool {
    match token_expires_at().await {
        Some(at) if at > 0.0 => at - browser::epoch_ms() <= REFRESH_LEAD_MS,
        _ => false,
    }
}

async fn reload_with_new_ticket(token: Option<String>) {
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return;
    };
    send_load(&token, current_time()).await;
}
