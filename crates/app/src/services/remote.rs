//! `RemoteService`: this tab's connection to its Google account's room on the
//! remote-control hub (ADR 20261018-63), and what it says about the other
//! devices. It knows nothing about playback: [`super::remote_bridge`] connects
//! it to the player, and the player reads [`remote_snapshot`] to route to another
//! device the way it routes to a TV.
//!
//! The .NET client spoke SignalR; the hub is now a plain WebSocket with JSON
//! frames (`docs/specs/remote-protocol.md`). What SignalR's client did for us is
//! done here: invocations matched to their answers by `id`, and automatic
//! reconnection forever, each attempt with a fresh ticket, because Cloud Run
//! drops every socket at its request timeout by design.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{Either, select};
use serde::Deserialize;
use tgd_core::remote::{
    CommandResult, DeviceHello, ErrorData, Frame, PlayerSnapshot, RemoteCommand, RoomState,
    SnapshotData, frame_type,
};
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::JsCast;
#[cfg(target_arch = "wasm32")]
use wasm_bindgen::prelude::*;

use crate::browser;
use crate::http;
#[cfg(target_arch = "wasm32")]
use crate::js::DotNetRef;
use crate::notify;
use crate::services::{auth, player, remote_bridge};

const HUB_PATH: &str = "/api/remote/hub";
const TICKET_PATH: &str = "/api/remote/ticket";
/// How long a Join may wait for the room.
const JOIN_TIMEOUT: Duration = Duration::from_secs(15);
/// SignalR's `ForeverRetry`: 0, 1, 2, 5 s, then every 10 s.
const RETRY_DELAYS_MS: [u64; 4] = [0, 1000, 2000, 5000];
const RETRY_AFTER_MS: u64 = 10_000;
/// SignalR's keepalive: a `Ping` frame this often, so the hub can tell a dead tab.
const KEEPALIVE_MS: f64 = 15_000.0;
/// SignalR's `serverTimeout`: a hub silent this long is gone (it pings every 15 s).
/// A page whose network dropped never gets a close event, so this is how it notices.
const SERVER_TIMEOUT_MS: f64 = 30_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Conn {
    Disconnected,
    Connecting,
    Connected,
    /// Connected before, now trying again. The bar says "Looking for…".
    Reconnecting,
}

/// The socket and the closures that keep its handlers alive.
#[cfg(target_arch = "wasm32")]
struct Socket {
    ws: web_sys::WebSocket,
    generation: u64,
    _on_open: Closure<dyn FnMut(web_sys::Event)>,
    _on_message: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _on_close: Closure<dyn FnMut(web_sys::CloseEvent)>,
}

#[cfg(target_arch = "wasm32")]
impl Socket {
    fn send(&self, text: &str) -> bool {
        self.ws.send_with_str(text).is_ok()
    }

    /// Detaches the handlers, so the browser does not call them afterwards, and closes.
    fn close(&self) {
        self.handle().close();
    }

    /// The socket without its handlers' closures, to close after they are gone.
    fn handle(&self) -> SocketHandle {
        SocketHandle(self.ws.clone())
    }
}

#[cfg(target_arch = "wasm32")]
struct SocketHandle(web_sys::WebSocket);

#[cfg(target_arch = "wasm32")]
impl SocketHandle {
    fn close(&self) {
        self.0.set_onopen(None);
        self.0.set_onmessage(None);
        self.0.set_onclose(None);
        let _ = self.0.close();
    }
}

/// On Android the socket is tokio-tungstenite's: frames to send go through a channel to its writer task.
#[cfg(not(target_arch = "wasm32"))]
struct Socket {
    generation: u64,
    tx: futures::channel::mpsc::UnboundedSender<String>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Socket {
    fn send(&self, text: &str) -> bool {
        self.tx.unbounded_send(text.to_owned()).is_ok()
    }

    /// Ends the channel: the writer closes the socket, and the reader stops calling back.
    fn close(&self) {
        self.tx.close_channel();
    }

    fn handle(&self) -> Self {
        Self {
            generation: self.generation,
            tx: self.tx.clone(),
        }
    }
}

struct State {
    initialized: bool,
    enabled: bool,
    me: Option<DeviceHello>,
    conn: Conn,
    socket: Option<Socket>,
    generation: u64,
    /// Waits for the socket in `open` to open (true) or fail (false).
    opening: Option<oneshot::Sender<bool>>,
    room: Option<RoomState>,
    /// This connection's id, from the reply to its Join.
    connection_id: Option<String>,
    snapshot_received_at: f64,
    /// Invocations waiting for the frame that answers them, by frame id.
    pending: HashMap<String, oneshot::Sender<Frame>>,
    next_id: u64,
    first_room: bool,
    ticking: bool,
    last_heard: f64,
    last_ping: f64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            initialized: false,
            enabled: false,
            me: None,
            conn: Conn::Disconnected,
            socket: None,
            generation: 0,
            opening: None,
            room: None,
            connection_id: None,
            snapshot_received_at: 0.0,
            pending: HashMap::new(),
            next_id: 0,
            first_room: false,
            ticking: false,
            last_heard: 0.0,
            last_ping: 0.0,
        }
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    #[cfg(target_arch = "wasm32")]
    static VISIBILITY: RefCell<Option<DotNetRef>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    crate::platform::check_ui_thread("remote");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn changed() {
    notify::remote_changed();
    player::on_remote_changed();
}

/* ---------- what the UI and the player read ---------- */

/// Switched on per browser while the feature is new (`remote.js`).
#[must_use]
pub fn enabled() -> bool {
    with(|s| s.enabled)
}

#[must_use]
pub fn me() -> Option<DeviceHello> {
    with(|s| s.me.clone())
}

#[must_use]
pub fn is_connected() -> bool {
    with(|s| s.conn == Conn::Connected)
}

#[must_use]
pub fn is_reconnecting() -> bool {
    with(|s| s.conn == Conn::Reconnecting)
}

#[must_use]
pub fn room() -> Option<RoomState> {
    with(|s| s.room.clone())
}

/// The active player's snapshot when the active player is another tab. `None`
/// when nobody is playing, or when this tab is the player.
#[must_use]
pub fn remote_snapshot() -> Option<PlayerSnapshot> {
    with(|s| remote_snapshot_of(s))
}

fn remote_snapshot_of(s: &State) -> Option<PlayerSnapshot> {
    if s.conn != Conn::Connected {
        return None;
    }
    let room = s.room.as_ref()?;
    let active = room.active_connection_id.as_ref()?;
    let snapshot = room.snapshot.as_ref().filter(|p| p.track.is_some())?;
    (Some(active) != s.connection_id.as_ref()).then(|| snapshot.clone())
}

/// The remote player's position, moved on locally between snapshots.
#[must_use]
pub fn remote_position() -> f64 {
    with(|s| {
        let Some(snapshot) = remote_snapshot_of(s) else {
            return 0.0;
        };
        if snapshot.state != "Playing" {
            return snapshot.position;
        }
        let position = snapshot.position + (browser::epoch_ms() - s.snapshot_received_at) / 1000.0;
        let duration = snapshot.track.as_ref().map_or(0.0, |t| t.duration);
        if duration > 0.0 {
            position.min(duration)
        } else {
            position
        }
    })
}

/// Shows the remote player in `state` before it has answered, so that a second press on the button means the opposite.
/// Its next snapshot decides. Returns the state it was in.
pub fn assume_state(state: &str) -> Option<String> {
    let position = remote_position();
    with(|s| {
        remote_snapshot_of(s)?;
        let snapshot = s.room.as_mut()?.snapshot.as_mut()?;
        snapshot.position = position;
        s.snapshot_received_at = browser::epoch_ms();
        Some(std::mem::replace(&mut snapshot.state, state.to_owned()))
    })
}

/* ---------- remote.js ---------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdleTimeouts {
    player_ms: f64,
    controller_ms: f64,
}

pub fn initialize() {
    if with(|s| s.initialized) {
        return;
    }
    let enabled = helpers::is_enabled();
    let me = helpers::identity();
    with(|s| {
        s.enabled = enabled;
        s.me = me;
        s.initialized = true;
    });
    changed();
}

pub async fn set_enabled(on: bool) {
    initialize();
    helpers::set_enabled(on);
    with(|s| s.enabled = on);
    if !on {
        disconnect();
    }
    changed();
}

/// Reports visibility changes to `on_change`; returns the current visibility.
pub fn watch_visibility(on_change: impl Fn(bool) + 'static) -> bool {
    helpers::watch_visibility(on_change)
}

/// (player, controller) idle thresholds in ms; the e2e suite shortens them.
#[must_use]
pub fn idle_timeouts() -> (f64, f64) {
    helpers::idle_timeouts().map_or((15.0 * 60_000.0, 60_000.0), |t| {
        (t.player_ms, t.controller_ms)
    })
}

/// `remote.js` on the web; the same keys in Rust on Android.
#[cfg(target_arch = "wasm32")]
mod helpers {
    use tgd_core::remote::DeviceHello;

    use super::{IdleTimeouts, VISIBILITY};
    use crate::js::{self, DotNetRef};

    pub fn is_enabled() -> bool {
        js::remote_is_enabled().unwrap_or(false)
    }

    pub fn set_enabled(on: bool) {
        let _ = js::remote_set_enabled(on);
    }

    pub fn identity() -> Option<DeviceHello> {
        js::remote_identity()
            .ok()
            .and_then(|v| js::from_js::<DeviceHello>(&v))
    }

    pub fn watch_visibility(on_change: impl Fn(bool) + 'static) -> bool {
        let callbacks = DotNetRef::new(move |name, args| {
            if name == "OnVisibilityChanged" {
                on_change(js::arg_bool(args, 0));
            }
        });
        let visible = js::remote_watch_visibility(callbacks.value()).unwrap_or(true);
        crate::platform::check_ui_thread("remote");
        VISIBILITY.with(|v| *v.borrow_mut() = Some(callbacks));
        visible
    }

    pub fn idle_timeouts() -> Option<IdleTimeouts> {
        js::remote_idle_timeouts()
            .ok()
            .and_then(|v| js::from_js::<IdleTimeouts>(&v))
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod helpers {
    use tgd_core::remote::DeviceHello;

    use super::IdleTimeouts;
    use crate::browser;

    const ENABLED_KEY: &str = "remote:enabled";
    const DEVICE_KEY: &str = "remote:device-id";
    const NAME_KEY: &str = "remote:device-name";
    const TAB_KEY: &str = "remote:tab-id";

    pub fn is_enabled() -> bool {
        browser::local_get(ENABLED_KEY).as_deref() == Some("1")
    }

    pub fn set_enabled(on: bool) {
        browser::local_set(ENABLED_KEY, if on { "1" } else { "0" });
    }

    fn uuid() -> String {
        super::command_id()
    }

    pub fn identity() -> Option<DeviceHello> {
        let device_id = browser::local_get(DEVICE_KEY).unwrap_or_else(|| {
            let id = uuid();
            browser::local_set(DEVICE_KEY, &id);
            id
        });
        let tab_id = browser::session_get(TAB_KEY).unwrap_or_else(|| {
            let id = uuid();
            crate::platform::native::session_set(TAB_KEY, &id);
            id
        });
        let name = browser::local_get(NAME_KEY)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Android · Cloud Booth".to_owned());
        serde_json::from_value(serde_json::json!({
            "deviceId": device_id,
            "tabId": tab_id,
            "name": name,
        }))
        .ok()
    }

    /// The app is the page: it is visible whenever it runs.
    pub fn watch_visibility(_on_change: impl Fn(bool) + 'static) -> bool {
        true
    }

    pub fn idle_timeouts() -> Option<IdleTimeouts> {
        None
    }
}

/// Waits for the room's first roster, so a page can tell whether another device
/// is playing before it decides anything (the playback restore does).
pub async fn wait_for_room(timeout: Duration) -> Option<RoomState> {
    initialize();
    if !enabled() {
        return None;
    }
    let deadline = browser::now_ms() + timeout.as_secs_f64() * 1000.0;
    while !with(|s| s.first_room) && browser::now_ms() < deadline {
        browser::sleep(Duration::from_millis(50)).await;
    }
    room()
}

/* ---------- the connection ---------- */

pub async fn connect() {
    let ready = with(|s| {
        if !s.enabled || s.me.is_none() || s.conn != Conn::Disconnected {
            return false;
        }
        s.conn = Conn::Connecting;
        true
    });
    if !ready {
        return;
    }
    match start().await {
        Ok(()) => {}
        Err(e) => {
            // Not an error banner: no token yet, offline, or a cold start. The
            // bridge tries again on its next tick.
            browser::log(&format!("[Remote] connect failed: {e}"));
            close_socket();
            with(|s| {
                if s.conn == Conn::Connecting {
                    s.conn = Conn::Disconnected;
                }
            });
        }
    }
    changed();
}

pub fn disconnect() {
    let had = with(|s| s.conn != Conn::Disconnected || s.socket.is_some());
    if !had {
        return;
    }
    with(|s| s.conn = Conn::Disconnected);
    close_socket();
    with(|s| {
        s.room = None;
        s.ticking = false;
    });
    changed();
}

/// Opens a socket with a fresh ticket and joins the room.
async fn start() -> Result<(), String> {
    let ticket = fetch_ticket()
        .await
        .map_err(|e| format!("no ticket: {e}"))?;
    // Switched off (or idled out) while the ticket was on its way: stay off,
    // or a socket nobody wants would keep a Cloud Run instance billed (§2.1).
    stopped()?;
    open(&ticket).await?;
    stopped()?;
    with(|s| {
        if matches!(s.conn, Conn::Connecting | Conn::Reconnecting) {
            s.conn = Conn::Connected;
        }
    });
    join().await?;
    stopped()
}

/// `Err` (and the socket closed) when a disconnect came in meanwhile.
fn stopped() -> Result<(), String> {
    if with(|s| s.conn == Conn::Disconnected) {
        close_socket();
        return Err("disconnected meanwhile".to_owned());
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn hub_url(ticket: &str) -> Option<String> {
    let location = browser::window()?.location();
    let scheme = if location.protocol().ok()?.eq_ignore_ascii_case("https:") {
        "wss"
    } else {
        "ws"
    };
    let host = location.host().ok()?;
    Some(format!(
        "{scheme}://{host}{HUB_PATH}?access_token={}",
        browser::escape_data(ticket)
    ))
}

/// Opens the hub socket on Android. A native client can set headers, so the ticket goes in `Authorization`
/// (never the URL) and `Origin` names the server, as its same-origin check wants.
#[cfg(not(target_arch = "wasm32"))]
async fn open(ticket: &str) -> Result<(), String> {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::{HeaderValue, header};

    use crate::platform::native as platform;

    close_socket();
    let url = platform::server_socket_url(HUB_PATH).ok_or_else(|| "no server".to_owned())?;
    let origin = platform::server_origin().ok_or_else(|| "no server".to_owned())?;
    let mut request = url.into_client_request().map_err(|e| e.to_string())?;
    let value = |v: String| HeaderValue::from_str(&v).map_err(|e| e.to_string());
    request
        .headers_mut()
        .insert(header::AUTHORIZATION, value(format!("Bearer {ticket}"))?);
    request.headers_mut().insert(header::ORIGIN, value(origin)?);
    let generation = with(|s| {
        s.generation += 1;
        s.generation
    });
    // The error never carries the request, which holds the ticket.
    let (stream, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(|e| format!("the hub refused the connection ({})", short_error(&e)))?;
    if with(|s| s.generation != generation) {
        return Err("disconnected meanwhile".to_owned());
    }
    let (mut sink, mut source) = stream.split();
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<String>();
    crate::platform::spawn(async move {
        while let Some(text) = rx.next().await {
            if sink.send(Message::text(text)).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });
    crate::platform::spawn(async move {
        while let Some(Ok(message)) = source.next().await {
            let current = with(|s| {
                s.last_heard = browser::epoch_ms();
                s.socket
                    .as_ref()
                    .is_some_and(|x| x.generation == generation)
            });
            if !current {
                return;
            }
            match message {
                Message::Text(text) => on_frame(text.as_str()),
                Message::Close(_) => break,
                _ => {}
            }
        }
        on_closed(generation);
    });
    with(|s| {
        s.last_heard = browser::epoch_ms();
        s.last_ping = browser::epoch_ms();
        s.socket = Some(Socket { generation, tx });
    });
    crate::platform::spawn(keep_alive(generation));
    Ok(())
}

/// A WebSocket error without anything from the request.
#[cfg(not(target_arch = "wasm32"))]
fn short_error(e: &tokio_tungstenite::tungstenite::Error) -> String {
    use tokio_tungstenite::tungstenite::Error;
    match e {
        Error::Http(response) => format!("HTTP {}", response.status().as_u16()),
        Error::Io(io) => io.kind().to_string(),
        Error::Tls(_) => "TLS".to_owned(),
        _ => "protocol".to_owned(),
    }
}

#[cfg(target_arch = "wasm32")]
async fn open(ticket: &str) -> Result<(), String> {
    close_socket();
    let url = hub_url(ticket).ok_or_else(|| "no location".to_owned())?;
    let ws = web_sys::WebSocket::new(&url).map_err(|e| browser::js_error_text(&e))?;
    let generation = with(|s| {
        s.generation += 1;
        s.generation
    });

    let on_open = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
        if let Some(tx) = with(|s| {
            (s.generation == generation)
                .then(|| s.opening.take())
                .flatten()
        }) {
            let _ = tx.send(true);
        }
    });
    let on_message =
        Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| {
            if with(|s| {
                s.last_heard = browser::epoch_ms();
                s.generation != generation
            }) {
                return;
            }
            if let Some(text) = e.data().as_string() {
                on_frame(&text);
            }
        });
    let on_close = Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |_: web_sys::CloseEvent| {
        on_closed(generation);
    });
    ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));

    let (tx, rx) = oneshot::channel();
    with(|s| {
        s.last_heard = browser::epoch_ms();
        s.last_ping = browser::epoch_ms();
        s.opening = Some(tx);
        s.socket = Some(Socket {
            ws,
            generation,
            _on_open: on_open,
            _on_message: on_message,
            _on_close: on_close,
        });
    });
    match rx.await {
        Ok(true) => {
            crate::platform::spawn(keep_alive(generation));
            Ok(())
        }
        _ => Err("the hub refused the connection".to_owned()),
    }
}

/// Pings the hub while this socket is current, and treats a silent hub as closed.
async fn keep_alive(generation: u64) {
    loop {
        browser::sleep(Duration::from_secs(1)).await;
        let now = browser::epoch_ms();
        let (current, silent, ping_due) = with(|s| {
            let current = s
                .socket
                .as_ref()
                .is_some_and(|x| x.generation == generation);
            (
                current,
                now - s.last_heard > SERVER_TIMEOUT_MS,
                now - s.last_ping >= KEEPALIVE_MS,
            )
        });
        if !current {
            return;
        }
        if silent {
            browser::log("[Remote] the hub went silent; reconnecting");
            // The handlers go with the socket in on_closed; the browser must not
            // call them afterwards.
            let handle = with(|s| s.socket.as_ref().map(Socket::handle));
            on_closed(generation);
            if let Some(handle) = handle {
                handle.close();
            }
            return;
        }
        if ping_due {
            with(|s| s.last_ping = now);
            send_frame(&Frame {
                kind: frame_type::PING.to_owned(),
                id: None,
                data: serde_json::json!({}),
            });
        }
    }
}

/// Closes the current socket without the reconnect an unexpected close starts.
fn close_socket() {
    let socket = with(|s| {
        s.generation += 1;
        s.opening = None;
        s.connection_id = None;
        s.pending.clear();
        s.socket.take()
    });
    if let Some(socket) = socket {
        socket.close();
    }
}

fn on_closed(generation: u64) {
    let current = with(|s| {
        s.socket
            .as_ref()
            .is_some_and(|x| x.generation == generation)
    });
    if !current {
        return;
    }
    // An attempt still opening learns it failed.
    if let Some(tx) = with(|s| s.opening.take()) {
        let _ = tx.send(false);
    }
    let reconnect = with(|s| {
        s.socket = None;
        s.connection_id = None;
        // Invocations waiting on this socket fail now (their senders drop).
        s.pending.clear();
        if s.conn == Conn::Connected {
            s.conn = Conn::Reconnecting;
            true
        } else {
            false
        }
    });
    if reconnect {
        changed();
        crate::platform::spawn(reconnect_forever());
    }
}

/// Keeps trying until connected or switched off.
async fn reconnect_forever() {
    let mut attempt = 0_usize;
    loop {
        let delay = RETRY_DELAYS_MS
            .get(attempt)
            .copied()
            .unwrap_or(RETRY_AFTER_MS);
        attempt += 1;
        if delay > 0 {
            browser::sleep(Duration::from_millis(delay)).await;
        }
        if with(|s| s.conn != Conn::Reconnecting) {
            return;
        }
        match start().await {
            Ok(()) => {
                changed();
                return;
            }
            Err(e) => {
                browser::log(&format!("[Remote] reconnect failed: {e}"));
                close_socket();
                with(|s| {
                    // A drop while joining leaves it Connected; try again.
                    if s.conn == Conn::Connected {
                        s.conn = Conn::Reconnecting;
                    }
                });
            }
        }
    }
}

fn next_id() -> String {
    with(|s| {
        s.next_id += 1;
        s.next_id.to_string()
    })
}

fn send_frame(frame: &Frame) -> bool {
    let Ok(text) = serde_json::to_string(frame) else {
        return false;
    };
    with(|s| s.socket.as_ref().is_some_and(|x| x.send(&text)))
}

/// Sends `frame` with a fresh id and waits for the frame that answers it.
async fn invoke(kind: &str, data: serde_json::Value, timeout: Option<Duration>) -> Option<Frame> {
    let id = next_id();
    let frame = Frame {
        kind: kind.to_owned(),
        id: Some(id.clone()),
        data,
    };
    let (tx, rx) = oneshot::channel();
    with(|s| s.pending.insert(id.clone(), tx));
    if !send_frame(&frame) {
        with(|s| s.pending.remove(&id));
        return None;
    }
    let answer = match timeout {
        None => rx.await.ok(),
        Some(t) => match select(rx, Box::pin(browser::sleep(t))).await {
            Either::Left((answer, _)) => answer.ok(),
            Either::Right(_) => None,
        },
    };
    with(|s| s.pending.remove(&id));
    answer
}

async fn join() -> Result<(), String> {
    let me = me().ok_or_else(|| "no identity".to_owned())?;
    let data = serde_json::to_value(&me).map_err(|e| e.to_string())?;
    let answer = invoke(frame_type::JOIN, data, Some(JOIN_TIMEOUT))
        .await
        .ok_or_else(|| "no answer to Join".to_owned())?;
    if answer.kind != frame_type::ROOM {
        return Err(error_message(&answer));
    }
    let room: RoomState = serde_json::from_value(answer.data).map_err(|e| e.to_string())?;
    with(|s| {
        s.connection_id.clone_from(&room.connection_id);
        s.first_room = true;
    });
    set_room(room);
    remote_bridge::on_joined();
    changed();
    Ok(())
}

fn error_message(frame: &Frame) -> String {
    serde_json::from_value::<ErrorData>(frame.data.clone())
        .map_or_else(|_| format!("unexpected {}", frame.kind), |e| e.message)
}

pub fn publish(snapshot: &PlayerSnapshot) {
    if !is_connected() {
        return;
    }
    let Ok(data) = serde_json::to_value(snapshot) else {
        return;
    };
    if !send_frame(&Frame {
        kind: frame_type::PUBLISH.to_owned(),
        id: None,
        data,
    }) {
        browser::log("[Remote] publish failed");
    }
}

/// Sends a command to the active player and waits for its answer.
pub async fn send(kind: &str, seconds: Option<f64>) -> CommandResult {
    let command_id = command_id();
    if !is_connected() {
        return CommandResult::reject(command_id, "not-connected");
    }
    let command = RemoteCommand {
        command_id: Some(command_id.clone()),
        kind: Some(kind.to_owned()),
        seconds,
    };
    let Ok(data) = serde_json::to_value(&command) else {
        return CommandResult::reject(command_id, "invalid-command");
    };
    match invoke(frame_type::SEND, data, None).await {
        Some(f) if f.kind == frame_type::RESULT => serde_json::from_value(f.data)
            .unwrap_or_else(|_| CommandResult::reject(command_id, "invalid-result")),
        Some(f) => CommandResult::reject(command_id, error_message(&f)),
        None => CommandResult::reject(command_id, "connection-closed"),
    }
}

/// `Guid.NewGuid().ToString("N")`: 32 hex digits.
fn command_id() -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let part = || (crate::platform::random() * f64::from(u32::MAX)) as u32;
    format!("{:08x}{:08x}{:08x}{:08x}", part(), part(), part(), part())
}

fn on_frame(text: &str) {
    let Ok(frame) = serde_json::from_str::<Frame>(text) else {
        browser::log("[Remote] unreadable frame");
        return;
    };
    // An answer to one of ours.
    if let Some(id) = &frame.id
        && matches!(
            frame.kind.as_str(),
            frame_type::ROOM | frame_type::RESULT | frame_type::ERROR
        )
        && let Some(tx) = with(|s| s.pending.remove(id))
    {
        let _ = tx.send(frame);
        return;
    }
    match frame.kind.as_str() {
        frame_type::ROOM => {
            if let Ok(room) = serde_json::from_value::<RoomState>(frame.data) {
                set_room(room);
                changed();
            }
        }
        frame_type::SNAPSHOT => {
            let Ok(data) = serde_json::from_value::<SnapshotData>(frame.data) else {
                return;
            };
            let applies = with(|s| {
                s.room.as_ref().is_some_and(|r| {
                    r.active_connection_id.as_deref() == Some(data.connection_id.as_str())
                })
            });
            if !applies {
                return;
            }
            let Some(mut room) = room() else { return };
            room.snapshot = Some(data.snapshot);
            set_room(room);
            changed();
        }
        frame_type::SUPERSEDED => remote_bridge::on_superseded(),
        frame_type::COMMAND => {
            let Some(id) = frame.id else { return };
            let command = serde_json::from_value::<RemoteCommand>(frame.data).unwrap_or_default();
            crate::platform::spawn(async move {
                let result = remote_bridge::handle(command).await;
                if let Ok(data) = serde_json::to_value(&result) {
                    send_frame(&Frame {
                        kind: frame_type::RESULT.to_owned(),
                        id: Some(id),
                        data,
                    });
                }
            });
        }
        frame_type::ERROR => browser::log(&format!("[Remote] hub: {}", error_message(&frame))),
        // Keepalive: hearing it is the point (see `last_heard`).
        frame_type::PING => {}
        _ => {}
    }
}

fn set_room(mut room: RoomState) {
    // Only the reply to Join names this connection; keep it out of the roster copy.
    room.connection_id = None;
    with(|s| {
        s.room = Some(room);
        s.snapshot_received_at = browser::epoch_ms();
    });
    tick();
}

/// While a remote player plays, the bar's clock has to move between snapshots.
fn tick() {
    let playing = remote_snapshot().is_some_and(|s| s.state == "Playing");
    if !playing {
        with(|s| s.ticking = false);
        return;
    }
    if with(|s| std::mem::replace(&mut s.ticking, true)) {
        return;
    }
    crate::platform::spawn(async {
        loop {
            browser::sleep(Duration::from_secs(1)).await;
            if !with(|s| s.ticking) || !remote_snapshot().is_some_and(|s| s.state == "Playing") {
                break;
            }
            changed();
        }
        with(|s| s.ticking = false);
    });
}

/// Trades this tab's Google token for a one-minute ticket. The token goes in a
/// header, never in a URL; the ticket is what the WebSocket URL carries.
async fn fetch_ticket() -> Result<String, String> {
    #[derive(Deserialize)]
    struct TicketResponse {
        ticket: String,
    }
    let token = auth::current_token().await.ok_or("not signed in")?;
    // A browser names its origin by itself.
    #[cfg(target_arch = "wasm32")]
    let response = http::post(TICKET_PATH, &token).await?;
    #[cfg(not(target_arch = "wasm32"))]
    let response = {
        let origin = crate::platform::native::server_origin().ok_or("no server")?;
        let header = Some(("Origin", origin.as_str()));
        http::send_with("POST", TICKET_PATH, Some(&token), None, header).await?
    };
    if !response.ok() {
        return Err(format!("HTTP {}", response.status));
    }
    serde_json::from_slice::<TicketResponse>(&response.body)
        .map(|t| t.ticket)
        .map_err(|_| "an unreadable answer".to_owned())
}
