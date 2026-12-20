//! Remote control (`RemoteEndpoints.cs`, `RemoteHub.cs`, ADR 20261018-63): the ticket endpoint and the
//! WebSocket hub that replaces SignalR (`docs/specs/remote-protocol.md`). The room is never chosen by
//! the client: it is the user key from the ticket, bound before the upgrade.

pub mod rooms;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use serde::Serialize;
use tgd_core::remote::{
    CLOSE_NOT_JOINED, CommandResult, DeviceHello, ErrorData, Frame, PlayerSnapshot, RemoteCommand,
    SnapshotData, command_kind, frame_type,
};
use tokio::sync::{mpsc, oneshot};

use self::rooms::RemoteRooms;
use crate::config::utf16_len;
use crate::web::{self, is_same_origin, request_host};
use crate::{AppState, b64};

pub const HUB_PATH: &str = "/api/remote/hub";
/// A snapshot is well under 1 KB.
pub const MAX_MESSAGE_BYTES: usize = 32 * 1024;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// SignalR's `KeepAliveInterval`: a `Ping` frame this often, so a client can tell a dead server.
const PING_INTERVAL: Duration = Duration::from_secs(15);
/// SignalR's `ClientTimeoutInterval`: a client that sent nothing for this long is gone. Clients send
/// `Ping` every 15 s; a WebSocket pong does not count, as the browser answers those on its own even
/// when the page has lost its network.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(30);

/// `POST /api/remote/ticket`: a tab trades its Google token (in a header, never a URL) for a ticket.
pub async fn ticket(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    if !is_same_origin(&headers, &request_host(&headers, &uri)) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    let token = web::authorization(&headers, "Bearer", false).unwrap_or("");
    match state.identity.identify(token).await {
        Some(user) => web::json(
            StatusCode::OK,
            &serde_json::json!({ "ticket": state.identity.issue_ticket(&user) }),
        ),
        None => web::empty(StatusCode::UNAUTHORIZED),
    }
}

/// The user key a validated ticket named, for the hub handler.
#[derive(Clone)]
pub struct UserKey(pub String);

/// The ticket is checked before the upgrade, so a bad one is a plain 401, not a socket to tear down.
pub async fn authorize_hub(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    if !is_same_origin(headers, &request_host(headers, request.uri())) {
        return web::empty(StatusCode::FORBIDDEN);
    }
    // A browser cannot set headers on a WebSocket, so it sends the ticket as ?access_token=.
    let ticket = match web::authorization(headers, "Bearer", false) {
        Some(t) => Some(t.to_owned()),
        None => web::query_param(request.uri(), "access_token"),
    };
    let Some(user_key) = state.identity.validate_ticket(ticket.as_deref()) else {
        return web::empty(StatusCode::UNAUTHORIZED);
    };
    request.extensions_mut().insert(UserKey(user_key));
    next.run(request).await
}

/// `GET /api/remote/hub`.
pub async fn hub(State(state): State<Arc<AppState>>, request: Request<Body>) -> Response {
    let Some(UserKey(user_key)) = request.extensions().get::<UserKey>().cloned() else {
        return web::empty(StatusCode::UNAUTHORIZED);
    };
    let (mut parts, _) = request.into_parts();
    let upgrade = match <WebSocketUpgrade as axum::extract::FromRequestParts<Arc<AppState>>>::from_request_parts(
        &mut parts, &state,
    )
    .await
    {
        Ok(u) => u,
        Err(rejection) => return axum::response::IntoResponse::into_response(rejection),
    };
    upgrade
        .max_message_size(MAX_MESSAGE_BYTES)
        .max_frame_size(MAX_MESSAGE_BYTES)
        .on_upgrade(move |socket| connection(state, user_key, socket))
}

type Outbox = mpsc::UnboundedSender<Message>;

/// Connections per room (SignalR's groups), and the commands waiting for a player's answer.
#[derive(Default)]
pub struct Hub {
    pub rooms: RemoteRooms,
    groups: Mutex<HashMap<String, Vec<(String, Outbox)>>>,
    pending: Mutex<HashMap<String, (String, oneshot::Sender<CommandResult>)>>,
    invocations: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Hub {
    fn add(&self, user_key: &str, connection_id: &str, outbox: Outbox) {
        lock(&self.groups)
            .entry(user_key.to_owned())
            .or_default()
            .push((connection_id.to_owned(), outbox));
    }

    fn remove(&self, user_key: &str, connection_id: &str) {
        let mut groups = lock(&self.groups);
        if let Some(members) = groups.get_mut(user_key) {
            members.retain(|(id, _)| id != connection_id);
            if members.is_empty() {
                groups.remove(user_key);
            }
        }
        // Commands waiting on this connection fail now rather than at their timeout.
        lock(&self.pending).retain(|_, (target, _)| target != connection_id);
    }

    /// Sends to every connection of the room except `except`.
    fn broadcast<T: Serialize>(&self, user_key: &str, except: Option<&str>, kind: &str, data: &T) {
        let Some(text) = encode(kind, None, data) else {
            return;
        };
        if let Some(members) = lock(&self.groups).get(user_key) {
            for (id, outbox) in members {
                if Some(id.as_str()) != except {
                    let _ = outbox.send(Message::Text(text.clone()));
                }
            }
        }
    }

    fn send_to(&self, user_key: &str, connection_id: &str, message: Message) -> bool {
        lock(&self.groups)
            .get(user_key)
            .and_then(|m| m.iter().find(|(id, _)| id == connection_id))
            .is_some_and(|(_, outbox)| outbox.send(message).is_ok())
    }

    /// Forwards a command to the active player and waits for its `Result`.
    async fn invoke(
        &self,
        user_key: &str,
        target: &str,
        command: &RemoteCommand,
    ) -> Option<CommandResult> {
        let invocation = self.invocations.fetch_add(1, Ordering::Relaxed).to_string();
        let text = encode(frame_type::COMMAND, Some(invocation.clone()), command)?;
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(invocation.clone(), (target.to_owned(), tx));
        if !self.send_to(user_key, target, Message::Text(text)) {
            lock(&self.pending).remove(&invocation);
            return None;
        }
        let answer = tokio::time::timeout(COMMAND_TIMEOUT, rx).await;
        lock(&self.pending).remove(&invocation);
        answer.ok().and_then(Result::ok)
    }

    fn complete(&self, from: &str, invocation: &str, result: CommandResult) {
        let mut pending = lock(&self.pending);
        if pending
            .get(invocation)
            .is_some_and(|(target, _)| target == from)
            && let Some((_, tx)) = pending.remove(invocation)
        {
            let _ = tx.send(result);
        }
    }
}

fn encode<T: Serialize>(kind: &str, id: Option<String>, data: &T) -> Option<Utf8Bytes> {
    let frame = Frame::new(kind, id, data).ok()?;
    serde_json::to_string(&frame).ok().map(Utf8Bytes::from)
}

fn valid(value: Option<&str>, max: usize) -> bool {
    value.is_some_and(|v| !v.trim().is_empty() && utf16_len(v) <= max)
}

struct Connection {
    state: Arc<AppState>,
    user_key: String,
    id: String,
    outbox: Outbox,
    joined: bool,
}

impl Connection {
    fn reply<T: Serialize>(&self, kind: &str, id: Option<String>, data: &T) {
        if let Some(text) = encode(kind, id, data) {
            let _ = self.outbox.send(Message::Text(text));
        }
    }

    fn refuse(&self, id: Option<String>, message: &str) {
        self.reply(
            frame_type::ERROR,
            id,
            &ErrorData {
                message: message.to_owned(),
            },
        );
    }

    fn close(&self, reason: &str) {
        let _ = self.outbox.send(Message::Close(Some(CloseFrame {
            code: CLOSE_NOT_JOINED,
            reason: reason.into(),
        })));
    }

    fn hub(&self) -> &Hub {
        &self.state.hub
    }

    /// One client frame. `false` ends the connection.
    async fn handle(&mut self, text: &str) -> bool {
        let Ok(frame) = serde_json::from_str::<Frame>(text) else {
            if !self.joined {
                self.close("Join first");
                return false;
            }
            self.refuse(None, "Invalid frame");
            return true;
        };
        if !self.joined && frame.kind != frame_type::JOIN {
            self.close("Join first");
            return false;
        }
        match frame.kind.as_str() {
            frame_type::JOIN => self.join(frame),
            frame_type::PUBLISH => self.publish(frame),
            frame_type::SEND => self.send(frame).await,
            frame_type::RESULT => self.result(frame),
            frame_type::PING => {}
            _ => self.refuse(frame.id, "Unknown frame type"),
        }
        true
    }

    fn join(&mut self, frame: Frame) {
        let Ok(hello) = serde_json::from_value::<DeviceHello>(frame.data) else {
            return self.refuse(frame.id, "Invalid device");
        };
        if !valid(Some(&hello.device_id), 64)
            || !valid(Some(&hello.tab_id), 64)
            || !valid(Some(&hello.name), 80)
        {
            return self.refuse(frame.id, "Invalid device");
        }
        let room = self.hub().rooms.room(&self.user_key);
        let name = hello.name.clone();
        if !room.join(&self.id, hello) {
            return self.refuse(frame.id, "Too many devices in this room");
        }
        self.joined = true;
        tracing::info!(device = %name, room = &self.user_key[..8], "Remote: device joined");
        let mut state = room.state();
        self.hub()
            .broadcast(&self.user_key, Some(&self.id), frame_type::ROOM, &state);
        state.connection_id = Some(self.id.clone());
        self.reply(frame_type::ROOM, frame.id, &state);
    }

    fn publish(&self, frame: Frame) {
        let Ok(mut snapshot) = serde_json::from_value::<PlayerSnapshot>(frame.data) else {
            return self.refuse(frame.id, "Invalid snapshot");
        };
        let room = self.hub().rooms.room(&self.user_key);
        let Some(hello) = room.hello_of(&self.id) else {
            return self.refuse(frame.id, "Join first");
        };
        if snapshot.v != PlayerSnapshot::VERSION {
            return self.refuse(frame.id, "Unsupported snapshot version");
        }
        if let Some(t) = &snapshot.track
            && (!valid(Some(&t.file_id), 200) || t.title.as_deref().map_or(0, utf16_len) > 500)
        {
            return self.refuse(frame.id, "Invalid track");
        }
        // Who published is what the connection says, not what the payload claims.
        snapshot.device_id = hello.device_id;
        snapshot.device_name = hello.name;

        let (active_changed, superseded) = room.publish(&self.id, snapshot.clone());
        if let Some(previous) = superseded
            && let Some(text) = encode(frame_type::SUPERSEDED, None, &serde_json::json!({}))
        {
            self.hub()
                .send_to(&self.user_key, &previous, Message::Text(text));
        }
        if active_changed {
            self.hub()
                .broadcast(&self.user_key, None, frame_type::ROOM, &room.state());
        } else if room.active_connection_id().as_deref() == Some(self.id.as_str()) {
            let data = SnapshotData {
                connection_id: self.id.clone(),
                snapshot,
            };
            self.hub()
                .broadcast(&self.user_key, Some(&self.id), frame_type::SNAPSHOT, &data);
        }
    }

    async fn send(&self, frame: Frame) {
        let Ok(command) = serde_json::from_value::<RemoteCommand>(frame.data) else {
            return self.refuse(frame.id, "Invalid command");
        };
        let result = self.dispatch(&command).await;
        self.reply(frame_type::RESULT, frame.id, &result);
    }

    async fn dispatch(&self, command: &RemoteCommand) -> CommandResult {
        let id = command.command_id.clone().unwrap_or_default();
        let known = command
            .kind
            .as_deref()
            .is_some_and(|k| command_kind::ALL.contains(&k));
        if !known || !valid(command.command_id.as_deref(), 64) {
            return CommandResult::reject(id, "unknown-command");
        }
        if command.seconds.is_some_and(|s| !s.is_finite() || s < 0.0) {
            return CommandResult::reject(id, "invalid-position");
        }
        let room = self.hub().rooms.room(&self.user_key);
        let Some(target) = room.active_connection_id().filter(|t| *t != self.id) else {
            return CommandResult::reject(id, "no-player");
        };
        self.hub()
            .invoke(&self.user_key, &target, command)
            .await
            .unwrap_or_else(|| CommandResult::reject(id, "player-unreachable"))
    }

    fn result(&self, frame: Frame) {
        let (Some(invocation), Ok(result)) = (
            frame.id,
            serde_json::from_value::<CommandResult>(frame.data),
        ) else {
            return;
        };
        self.hub().complete(&self.id, &invocation, result);
    }
}

async fn connection(state: Arc<AppState>, user_key: String, socket: WebSocket) {
    let mut raw = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    let id = b64::encode(&raw);
    let (outbox, mut inbox) = mpsc::unbounded_channel::<Message>();
    state.hub.add(&user_key, &id, outbox.clone());

    let (mut sink, mut stream) = socket.split();
    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(PING_INTERVAL);
        ping.tick().await;
        loop {
            let message = tokio::select! {
                m = inbox.recv() => match m { Some(m) => m, None => break },
                _ = ping.tick() => match encode(frame_type::PING, None, &serde_json::json!({})) {
                    Some(text) => Message::Text(text),
                    None => continue,
                },
            };
            let closing = matches!(message, Message::Close(_));
            if sink.send(message).await.is_err() || closing {
                break;
            }
        }
    });

    let mut conn = Connection {
        state: state.clone(),
        user_key: user_key.clone(),
        id: id.clone(),
        outbox,
        joined: false,
    };
    let mut heard = tokio::time::Instant::now();
    loop {
        let wait = CLIENT_TIMEOUT.saturating_sub(heard.elapsed());
        let Ok(Some(Ok(message))) = tokio::time::timeout(wait, stream.next()).await else {
            break;
        };
        let keep = match message {
            Message::Text(text) => {
                heard = tokio::time::Instant::now();
                conn.handle(text.as_str()).await
            }
            Message::Binary(_) => conn.handle("").await,
            Message::Close(_) => false,
            Message::Ping(_) | Message::Pong(_) => true,
        };
        if !keep {
            break;
        }
    }
    drop(conn);

    // Leave: the room hears it, and an empty room is dropped.
    state.hub.remove(&user_key, &id);
    let room = state.hub.rooms.room(&user_key);
    room.leave(&id);
    state
        .hub
        .broadcast(&user_key, None, frame_type::ROOM, &room.state());
    state.hub.rooms.drop_if_empty(&user_key);
    let _ = writer.await;
}
