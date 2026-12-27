//! The person's Spotify playlists and liked tracks (ADR 20261222-46), through the server's `/api/spotify/*`.
//!
//! What Spotify sends lives in memory only and goes when the page or the app does: its terms allow no lasting
//! copy, so nothing here is written to `localStorage`, IndexedDB or the file cache. None of it reaches the player.
//! The connection belongs to the person's Google account and is kept by the server: this device holds nothing of it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use tgd_core::spotify::{Page, Playlist, Status, Track};

use crate::http;
use crate::notify;
use crate::platform;
use crate::services::auth;

/// The sealed session the Android app kept until 2026-12-26. Sent once more, so the server can carry it over.
#[cfg(not(target_arch = "wasm32"))]
const OLD_SESSION_KEY: &str = "spotify-session:v1";
/// The sidebar stops here; Spotify gives 50 playlists per request.
const MAX_PLAYLIST_PAGES: usize = 10;

/// Why a list is not there, in words for the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem(pub String);

#[derive(Debug, Clone)]
pub struct Loaded<T> {
    pub items: Vec<T>,
    pub total: Option<u32>,
    pub next: Option<u32>,
    pub loading: bool,
    pub problem: Option<Problem>,
}

impl<T> Default for Loaded<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            total: None,
            next: None,
            loading: false,
            problem: None,
        }
    }
}

/// A sign-in in progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linking {
    /// Spotify's sign-in page.
    pub url: String,
    /// The number the browser shows when it is not this one.
    pub code: String,
}

#[derive(Default)]
struct State {
    started: bool,
    available: bool,
    status: Option<Status>,
    /// The connection ended by itself: say so, and offer to connect again.
    ended: bool,
    linking: Option<Linking>,
    link_problem: Option<Problem>,
    playlists: Loaded<Playlist>,
    lists: HashMap<String, Loaded<Track>>,
    /// Counts connections and sign-ins, so an answer that arrives after a change is dropped.
    generation: u64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    platform::check_ui_thread("spotify");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn change(f: impl FnOnce(&mut State)) {
    with(f);
    notify::spotify_changed();
}

/* ---------- what the pages read ---------- */

/// The server has a Spotify client, and this device may show it.
pub fn available() -> bool {
    with(|s| s.available)
}

/// `None` until the server has answered.
pub fn status() -> Option<Status> {
    with(|s| s.status.clone())
}

pub fn connected() -> bool {
    with(|s| s.status.as_ref().is_some_and(|s| s.connected))
}

pub fn ended() -> bool {
    with(|s| s.ended)
}

pub fn linking() -> Option<Linking> {
    with(|s| s.linking.clone())
}

pub fn link_problem() -> Option<Problem> {
    with(|s| s.link_problem.clone())
}

pub fn playlists() -> Loaded<Playlist> {
    with(|s| s.playlists.clone())
}

pub fn list(key: &str) -> Loaded<Track> {
    with(|s| s.lists.get(key).cloned().unwrap_or_default())
}

/* ---------- requests ---------- */

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// The Spotify connection is gone; `true` when it ended by itself.
    NotConnected(bool),
    Other(String),
}

#[derive(Deserialize)]
struct Refusal {
    error: Option<String>,
    retry_after: Option<u64>,
}

/// The server's refusal in words. `error` codes: docs/specs/api.md.
fn failure(status: u16, body: &[u8]) -> Failure {
    let refusal = serde_json::from_slice::<Refusal>(body).unwrap_or(Refusal {
        error: None,
        retry_after: None,
    });
    let text = match (status, refusal.error.as_deref().unwrap_or("")) {
        (_, "not_connected") => return Failure::NotConnected(false),
        (_, "reconnect") => return Failure::NotConnected(true),
        (_, "spotify_forbidden") => {
            "Spotify refused this. The account must be on the app's user list in Spotify's developer dashboard, and the app's owner needs Premium.".to_owned()
        }
        (_, "not_found") => {
            "Spotify doesn't give this playlist to other apps (its own editorial playlists, for example). Open it in Spotify instead.".to_owned()
        }
        (_, "quota") => {
            "Spotify's request quota for this app is used up. Try again later.".to_owned()
        }
        (_, "store_unavailable") => {
            "Cloud Booth could not look up your Spotify connection. Try again in a minute.".to_owned()
        }
        (_, "rate_limited") => match refusal.retry_after {
            Some(s) => format!("Spotify asks to wait {s} seconds. Then try again."),
            None => "Spotify asks to slow down. Try again in a minute.".to_owned(),
        },
        (_, "busy") => "Too many sign-ins in progress. Try again in ten minutes.".to_owned(),
        (_, "spotify_unavailable") => "Spotify is not set up on this server.".to_owned(),
        (401, _) => "Signed out of Google. Sign in again to see Spotify.".to_owned(),
        (403, _) => "This Google account may not use the app.".to_owned(),
        _ => format!("Spotify did not answer (HTTP {status}). Try again."),
    };
    Failure::Other(text)
}

fn old_session() -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        None
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        platform::local_get(OLD_SESSION_KEY)
    }
}

fn drop_old_session() {
    #[cfg(not(target_arch = "wasm32"))]
    if old_session().is_some() {
        platform::local_remove(OLD_SESSION_KEY);
    }
}

async fn call(method: &str, path: &str, body: Option<&str>) -> Result<http::Response, Failure> {
    let token = auth::get_token()
        .await
        .filter(|t| !t.is_empty())
        .ok_or_else(|| failure(401, b""))?;
    let session = old_session();
    let response = http::send_with(
        method,
        path,
        Some(&token),
        body.map(|b| ("application/json", b)),
        session.as_deref().map(|s| ("X-Spotify-Session", s)),
    )
    .await
    .map_err(|e| Failure::Other(format!("The server did not answer: {e}")))?;
    if response.ok() {
        Ok(response)
    } else {
        Err(failure(response.status, &response.body))
    }
}

fn parse<T: DeserializeOwned>(body: &[u8]) -> Result<T, Failure> {
    serde_json::from_slice(body)
        .map_err(|_| Failure::Other("The server's answer did not parse. Try again.".to_owned()))
}

#[derive(Deserialize)]
struct PageAnswer<T> {
    page: Page<T>,
}

/// One page of a list. A `playlist` goes in the body: its id stays out of every URL, and so out of the logs.
async fn page<T: DeserializeOwned>(
    path: &str,
    playlist: Option<&str>,
    offset: u32,
) -> Result<Page<T>, Failure> {
    let url = format!("{path}?offset={offset}");
    let body = playlist.map(|id| serde_json::json!({ "id": id }).to_string());
    let method = if body.is_some() { "POST" } else { "GET" };
    let response = call(method, &url, body.as_deref()).await?;
    let answer: PageAnswer<T> = parse(&response.body)?;
    Ok(answer.page)
}

/* ---------- the connection ---------- */

/// Forgets every Spotify list and that there was a connection.
fn clear(ended: bool) {
    change(|s| {
        s.generation += 1;
        s.status = Some(Status::default());
        s.ended = ended;
        s.linking = None;
        s.link_problem = None;
        s.playlists = Loaded::default();
        s.lists.clear();
    });
}

/// A TV is not among the devices Spotify's terms name, and nothing on it could open a track (ADR §4).
fn device_allowed() -> bool {
    #[cfg(target_os = "android")]
    {
        !crate::android::bridge::is_television()
    }
    #[cfg(not(target_os = "android"))]
    {
        true
    }
}

#[derive(Deserialize)]
struct ConfigAnswer {
    available: bool,
}

/// Asks once whether Spotify is set up and connected. Anything but a clear yes leaves the sidebar as it was.
pub async fn start() {
    if with(|s| std::mem::replace(&mut s.started, true)) || !device_allowed() {
        return;
    }
    let available = match http::send("GET", "api/spotify/config", None, None).await {
        Ok(r) if r.ok() => parse::<ConfigAnswer>(&r.body).is_ok_and(|c| c.available),
        _ => {
            // No answer: ask again when the sidebar is next built.
            with(|s| s.started = false);
            return;
        }
    };
    if !available {
        return;
    }
    change(|s| s.available = true);
    refresh_status().await;
}

/// Asks again when the connection page opens: another device may have connected or disconnected meanwhile.
pub async fn recheck() {
    if with(|s| s.status.is_some() && s.linking.is_none()) {
        refresh_status().await;
    }
}

/// Asks the server whether an account is connected, then loads its playlists unless they are here.
pub async fn refresh_status() {
    let generation = with(|s| s.generation);
    let answer = match call("GET", "api/spotify/status", None).await {
        Ok(r) => parse::<Status>(&r.body),
        Err(f) => Err(f),
    };
    if with(|s| s.generation) != generation {
        return;
    }
    match answer {
        Ok(status) => {
            // The server has what this device held.
            drop_old_session();
            let was = connected();
            if !status.connected {
                if was {
                    clear(false);
                } else {
                    change(|s| {
                        s.status = Some(status);
                        s.link_problem = None;
                    });
                }
                return;
            }
            change(|s| {
                s.status = Some(status);
                s.ended = false;
                s.link_problem = None;
            });
            if !was {
                load_playlists().await;
            }
        }
        Err(Failure::NotConnected(ended)) => clear(ended),
        Err(Failure::Other(text)) => change(|s| s.link_problem = Some(Problem(text))),
    }
}

#[derive(Deserialize)]
struct ConnectAnswer {
    authorize_url: String,
    poll_secret: String,
    code: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct CollectAnswer {
    status: String,
    reason: Option<String>,
}

/// Starts a sign-in and waits for it: the page shows the link to Spotify meanwhile.
pub async fn connect() {
    let generation = with(|s| {
        s.generation += 1;
        s.link_problem = None;
        s.generation
    });
    let current = move || with(|s| s.generation) == generation;
    let stop = move |text: String| {
        if current() {
            change(|s| {
                s.linking = None;
                s.link_problem = Some(Problem(text));
            });
        }
    };
    let started: ConnectAnswer = match call("POST", "api/spotify/connect", None)
        .await
        .and_then(|r| parse(&r.body))
    {
        Ok(a) => a,
        Err(Failure::Other(text)) => return stop(text),
        Err(Failure::NotConnected(_)) => return stop("Try again.".to_owned()),
    };
    if !current() {
        return;
    }
    change(|s| {
        s.linking = Some(Linking {
            url: started.authorize_url,
            code: started.code,
        });
    });

    let body = serde_json::json!({ "poll_secret": started.poll_secret }).to_string();
    let interval = started.interval.clamp(1, 30);
    for _ in 0..started.expires_in / interval {
        platform::sleep(Duration::from_secs(interval)).await;
        if !current() {
            return;
        }
        // A lost answer is asked again: the network may be back at the next one.
        let Ok(answer) = call("POST", "api/spotify/collect", Some(&body))
            .await
            .and_then(|r| parse::<CollectAnswer>(&r.body))
        else {
            continue;
        };
        if !current() {
            return;
        }
        match answer.status.as_str() {
            "pending" => {}
            "connected" => {
                change(|s| s.linking = None);
                refresh_status().await;
                return;
            }
            _ => {
                return stop(match answer.reason.as_deref() {
                    Some("denied") => {
                        "Spotify was not connected: the request was declined.".to_owned()
                    }
                    Some("store_unavailable") => {
                        "Cloud Booth could not save the connection. Try again in a minute."
                            .to_owned()
                    }
                    Some("expired") => "The sign-in took too long. Start it again.".to_owned(),
                    _ => "Spotify did not accept the sign-in. Try again.".to_owned(),
                });
            }
        }
    }
    stop("The sign-in took too long. Start it again.".to_owned());
}

/// Stops waiting for a sign-in.
pub fn cancel_connect() {
    change(|s| {
        s.generation += 1;
        s.linking = None;
    });
}

/// Ends the connection on every browser and device. True when the server confirmed it.
pub async fn disconnect() -> bool {
    match call("POST", "api/spotify/disconnect", None).await {
        Ok(_) => {
            clear(false);
            true
        }
        Err(Failure::NotConnected(_)) => {
            clear(false);
            true
        }
        Err(Failure::Other(text)) => {
            change(|s| s.link_problem = Some(Problem(format!("Still connected. {text}"))));
            false
        }
    }
}

/// Signing out of Cloud Booth forgets the lists here. The connection stays: it is the person's, on every device.
pub fn sign_out() {
    // Also a sign-in still waiting: it belongs to the account that is leaving.
    if available() {
        clear(false);
    }
    // The next account to sign in asks for itself.
    with(|s| {
        s.started = false;
        s.status = None;
    });
}

/* ---------- the lists ---------- */

/// Loads every playlist, page by page.
pub async fn load_playlists() {
    let generation = with(|s| s.generation);
    if with(|s| std::mem::replace(&mut s.playlists.loading, true)) {
        return;
    }
    change(|s| {
        s.playlists = Loaded {
            loading: true,
            ..Loaded::default()
        };
    });
    let mut offset = 0;
    for _ in 0..MAX_PLAYLIST_PAGES {
        let answer = page::<Playlist>("api/spotify/playlists", None, offset).await;
        if with(|s| s.generation) != generation {
            return;
        }
        match answer {
            Ok(p) => {
                change(|s| {
                    s.playlists.items.extend(p.items);
                    s.playlists.total = p.total;
                    s.playlists.next = p.next;
                });
                match p.next {
                    Some(n) => offset = n,
                    None => break,
                }
            }
            Err(Failure::NotConnected(ended)) => return clear(ended),
            Err(Failure::Other(text)) => {
                change(|s| s.playlists.problem = Some(Problem(text)));
                break;
            }
        }
    }
    change(|s| s.playlists.loading = false);
}

/// Loads a list's first page, unless some of it is here already.
pub async fn open(key: String) {
    if with(|s| s.lists.get(&key).is_none_or(|l| l.total.is_none())) {
        load_more(key).await;
    }
}

/// The first page of a list (`liked`, or a playlist's id), or the page after those already here.
pub async fn load_more(key: String) {
    let begin = with(|s| {
        let generation = s.generation;
        let list = s.lists.entry(key.clone()).or_default();
        let first = list.items.is_empty() && list.total.is_none();
        if list.loading || (!first && list.next.is_none()) {
            return None;
        }
        list.loading = true;
        list.problem = None;
        Some((generation, list.next.unwrap_or(0)))
    });
    let Some((generation, offset)) = begin else {
        return;
    };
    notify::spotify_changed();
    let (path, playlist) = if key == "liked" {
        ("api/spotify/liked", None)
    } else {
        ("api/spotify/playlist", Some(key.as_str()))
    };
    let answer = page::<Track>(path, playlist, offset).await;
    if with(|s| s.generation) != generation {
        return;
    }
    match answer {
        Ok(p) => change(|s| {
            let list = s.lists.entry(key).or_default();
            list.items.extend(p.items);
            list.total = Some(p.total.unwrap_or(0));
            list.next = p.next;
            list.loading = false;
        }),
        Err(Failure::NotConnected(ended)) => clear(ended),
        Err(Failure::Other(text)) => change(|s| {
            let list = s.lists.entry(key).or_default();
            list.loading = false;
            list.problem = Some(Problem(text));
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_has_words_and_an_ended_connection_is_told_apart() {
        let of = |status, body: &str| failure(status, body.as_bytes());
        assert_eq!(
            of(409, r#"{"error":"not_connected"}"#),
            Failure::NotConnected(false)
        );
        assert_eq!(
            of(409, r#"{"error":"reconnect"}"#),
            Failure::NotConnected(true)
        );
        for (status, body, words) in [
            (403, r#"{"error":"spotify_forbidden"}"#, "user list"),
            (403, r#"{"error":"not_allowed"}"#, "Google account"),
            (404, r#"{"error":"not_found"}"#, "Open it in Spotify"),
            (429, r#"{"error":"quota"}"#, "quota"),
            (
                429,
                r#"{"error":"rate_limited","retry_after":7}"#,
                "wait 7 seconds",
            ),
            (
                503,
                r#"{"error":"store_unavailable"}"#,
                "look up your Spotify connection",
            ),
            (401, "", "Signed out of Google"),
            (502, "<html>", "HTTP 502"),
        ] {
            match of(status, body) {
                Failure::Other(text) => assert!(text.contains(words), "{text}"),
                Failure::NotConnected(_) => panic!("{status} {body}"),
            }
        }
    }
}
