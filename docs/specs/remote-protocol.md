# Remote protocol (WebSocket)

What the Rust server's `/api/remote/hub` speaks. The .NET server speaks the same messages over SignalR until the cutover
([ADR 20261018-63](../decisions/20261018-63-remote-control.md), amendment 2026-12-20). Types live in
`crates/core/src/remote.rs`, ported from `TraktorGoogleDrive/Models/RemoteProtocol.cs`. JSON fields are camelCase, as
SignalR's JSON protocol wrote them.

## Connecting

1. `POST /api/remote/ticket` with `Authorization: Bearer <google access token>` (web: same-origin `Origin` required) →
   `{ticket}`, valid for 60 s, naming the user's room.
2. Open `wss://<host>/api/remote/hub?access_token=<ticket>` (web: same-origin `Origin` required).
3. The first client frame must be `Join`; anything else closes the socket with code 4400.

## Frames

Every frame is `{"type": <string>, "id"?: <string>, "data": <object>}`.

| Direction | `type` | `data` | Notes |
|---|---|---|---|
| client → server | `Join` | `DeviceHello {deviceId, tabId, name}` | Answered with a `Room` frame carrying the same `id`. That reply's `RoomState` also carries `connectionId`, the joining connection's own id (SignalR's `HubConnection.ConnectionId`), which the client compares with `activeConnectionId`; no other `Room` frame has it |
| client → server | `Publish` | `PlayerSnapshot` | A `Playing`/`Loading` publish makes this connection the active player (last press wins), and a change of active player sends everyone `Room`; otherwise the active player's publishes reach the others as `Snapshot`. `deviceId`/`deviceName` are overwritten from the connection's `Join` |
| client → server | `Send` | `RemoteCommand {commandId, kind, seconds?}` | Forwarded to the active player as `Command`; the answer comes back as `Result` with the same `id`, or `{ok:false, reason:"player-unreachable"}` after 5 s. Other rejects: `no-player`, `unknown-command`, `invalid-position` |
| server → client | `Room` | `RoomState` | On join, leave and active change |
| server → client | `Snapshot` | `{connectionId, snapshot: PlayerSnapshot}` | |
| server → client | `Superseded` | `{}` | Sent to the previous active player when another connection starts playing |
| server → client | `Command` | `RemoteCommand` | Must be answered with `Result` |
| both | `Result` | `CommandResult {commandId, ok, reason?}` | |
| server → client | `Error` | `{message}` | A client frame the hub refused (SignalR's `HubException`), with that frame's `id`; the socket stays open |
| both | `Ping` | `{}` | Keepalive, every 15 s. The hub closes a connection that sent no text frame for 30 s (a WebSocket pong does not count), and a client treats a hub silent for 30 s as gone and reconnects |

`kind` is one of `play`, `pause`, `seek` (with `seconds`), `next`, `previous` and `requestSnapshot`. `PlayerSnapshot.v` is 1.
