//! The remote-control wire protocol (ADR 20261018-63 §1, `docs/specs/remote-protocol.md`), ported
//! from `TraktorGoogleDrive/Models/RemoteProtocol.cs`. Fields are camelCase and every field is
//! written, nulls included, as SignalR's JSON protocol wrote them. A field the protocol does not
//! define is refused, not ignored, so nothing extra (a token, say) can ride along unnoticed.
//!
//! Nothing here may ever carry a Google access token or a URL built from one: snapshots carry ids
//! only, and each device builds its own media URLs from its own token.

use serde::{Deserialize, Serialize};

/// Sent by every tab when it joins its room.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct DeviceHello {
    pub device_id: String,
    pub tab_id: String,
    pub name: String,
}

/// One connected tab, as the room's roster shows it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct DeviceInfo {
    pub connection_id: String,
    pub device_id: String,
    pub name: String,
    pub is_active: bool,
}

/// The room as the hub sees it: who is connected and who is playing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct RoomState {
    pub devices: Vec<DeviceInfo>,
    pub active_connection_id: Option<String>,
    pub snapshot: Option<PlayerSnapshot>,
    /// The receiving connection's own id, in the reply to its `Join` only: SignalR told a client
    /// its `ConnectionId`, which it compares with `activeConnectionId` to tell "I am the player".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
}

/// What is loaded on the player. Ids and display text only.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct RemoteTrack {
    pub file_id: String,
    pub title: Option<String>,
    pub playlist_uuid: Option<String>,
    pub is_wav: bool,
    pub duration: f64,
}

/// Gig preview as the player is running it (ADR 20261018-47 §4).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct RemotePreview {
    pub start: f64,
    pub end: Option<f64>,
    pub note: Option<String>,
}

/// Published by the playing device on every state change, and every 10 s while playing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct PlayerSnapshot {
    /// [`PlayerSnapshot::VERSION`].
    pub v: i32,
    pub seq: i64,
    pub device_id: String,
    pub device_name: String,
    pub track: Option<RemoteTrack>,
    /// A `PlaybackState` name, or "Blocked" when autoplay was refused.
    pub state: String,
    pub position: f64,
    pub continuous: bool,
    pub preview_active: bool,
    pub preview: Option<RemotePreview>,
    pub queue_position: i32,
    pub queue_count: i32,
    /// The TV's name while the player is casting, otherwise null.
    pub cast_device_name: Option<String>,
    /// The player's Google session expired: it cannot fetch audio until someone signs in there.
    pub needs_sign_in: bool,
}

impl PlayerSnapshot {
    pub const VERSION: i32 = 1;

    /// "Playing" or "Loading": the states that take the active role.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        matches!(self.state.as_str(), "Playing" | "Loading")
    }
}

/// Command kinds. Absolute where possible, so a retry is harmless.
pub mod command_kind {
    pub const PLAY: &str = "play";
    pub const PAUSE: &str = "pause";
    pub const SEEK: &str = "seek";
    pub const NEXT: &str = "next";
    pub const PREVIOUS: &str = "previous";
    pub const REQUEST_SNAPSHOT: &str = "requestSnapshot";
    pub const ALL: [&str; 6] = [PLAY, PAUSE, SEEK, NEXT, PREVIOUS, REQUEST_SNAPSHOT];
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct RemoteCommand {
    pub command_id: Option<String>,
    pub kind: Option<String>,
    pub seconds: Option<f64>,
}

/// The player's answer to a command. `reason` is shown to the user on a reject.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct CommandResult {
    pub command_id: String,
    pub ok: bool,
    pub reason: Option<String>,
}

impl CommandResult {
    #[must_use]
    pub fn accept(id: impl Into<String>) -> Self {
        Self {
            command_id: id.into(),
            ok: true,
            reason: None,
        }
    }

    #[must_use]
    pub fn reject(id: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            command_id: id.into(),
            ok: false,
            reason: Some(reason.into()),
        }
    }
}

/// `Snapshot` frame data.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct SnapshotData {
    pub connection_id: String,
    pub snapshot: PlayerSnapshot,
}

/// `Error` frame data: a client frame the hub refused (SignalR's `HubException`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct ErrorData {
    pub message: String,
}

/// Every WebSocket frame: `{"type": …, "id"?: …, "data": …}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// Frame types.
pub mod frame_type {
    pub const JOIN: &str = "Join";
    pub const PUBLISH: &str = "Publish";
    pub const SEND: &str = "Send";
    pub const ROOM: &str = "Room";
    pub const SNAPSHOT: &str = "Snapshot";
    pub const SUPERSEDED: &str = "Superseded";
    pub const COMMAND: &str = "Command";
    pub const RESULT: &str = "Result";
    pub const ERROR: &str = "Error";
    /// Keepalive, both ways, every 15 s (SignalR's ping message). Browsers cannot see WebSocket
    /// control frames, so liveness is a text frame: either side drops a peer silent for 30 s.
    pub const PING: &str = "Ping";
}

/// Close code when the first frame is not `Join`.
pub const CLOSE_NOT_JOINED: u16 = 4400;

impl Frame {
    /// A frame carrying `data`.
    pub fn new<T: Serialize>(
        kind: &str,
        id: Option<String>,
        data: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self {
            kind: kind.to_owned(),
            id,
            data: serde_json::to_value(data)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_is_camel_case_with_nulls_and_v() -> Result<(), serde_json::Error> {
        let s = PlayerSnapshot {
            v: 1,
            state: "Paused".into(),
            ..PlayerSnapshot::default()
        };
        let json = serde_json::to_value(&s)?;
        assert_eq!(json["v"], 1);
        assert!(json.get("deviceId").is_some());
        assert!(json["track"].is_null());
        assert!(json.get("needsSignIn").is_some());
        Ok(())
    }

    #[test]
    fn unknown_fields_are_refused() {
        let r: Result<DeviceHello, _> =
            serde_json::from_str(r#"{"deviceId":"d","tabId":"t","name":"n","token":"x"}"#);
        assert!(r.is_err());
        let f: Result<Frame, _> = serde_json::from_str(r#"{"type":"Join","data":{},"extra":1}"#);
        assert!(f.is_err());
    }

    #[test]
    fn missing_fields_default() -> Result<(), serde_json::Error> {
        let c: RemoteCommand = serde_json::from_str(r#"{"commandId":"c1","kind":"play"}"#)?;
        assert_eq!(c.seconds, None);
        let f: Frame = serde_json::from_str(r#"{"type":"Join"}"#)?;
        assert!(f.data.is_null());
        Ok(())
    }
}
