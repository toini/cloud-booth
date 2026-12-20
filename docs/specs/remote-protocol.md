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
| client → server | `Join` | `DeviceHello {deviceId, tabId, name}` | Answered with a `Room` frame carrying the same `id` |
| client → server | `Publish` | `PlayerSnapshot` | Makes this connection the active player; others get `Snapshot` |
| client → server | `Send` | `RemoteCommand {commandId, kind, seconds?}` | Forwarded to the active player as `Command`; the answer comes back as `Result` with the same `id`, or `{ok:false, reason:"timeout"}` after 5 s |
| server → client | `Room` | `RoomState` | On join, leave and active change |
| server → client | `Snapshot` | `{connectionId, snapshot: PlayerSnapshot}` | |
| server → client | `Superseded` | `{}` | Another tab of the same device joined |
| server → client | `Command` | `RemoteCommand` | Must be answered with `Result` |
| both | `Result` | `CommandResult {commandId, ok, reason?}` | |

`kind` is one of `play`, `pause`, `seek` (with `seconds`), `next`, `previous` and `requestSnapshot`. `PlayerSnapshot.version` is 1.
