//! The remote hub over a real socket (`docs/specs/remote-protocol.md`): the ticket endpoint, the
//! guards before the upgrade, and two tabs of one user in one room (Publish → Snapshot,
//! Send → Command → Result).
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use common::*;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn serve() -> String {
    let host = host(&on(1000));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            host.app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr.to_string()
}

async fn ticket(addr: &str, token: &str, origin: Option<&str>) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(format!("http://{addr}/api/remote/ticket"))
        .header("authorization", format!("Bearer {token}"));
    if let Some(o) = origin {
        request = request.header("origin", o);
    }
    request.send().await.unwrap()
}

async fn mint(addr: &str) -> String {
    let response = ticket(
        addr,
        "fixture-access-token",
        Some(&format!("http://{addr}")),
    )
    .await;
    assert_eq!(response.status(), 200);
    let json: Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
    json["ticket"].as_str().unwrap().to_owned()
}

async fn connect(addr: &str, ticket: &str, origin: &str) -> Result<Ws, WsError> {
    let mut request = format!("ws://{addr}/api/remote/hub?access_token={ticket}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", origin.parse().unwrap());
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(ws, _)| ws)
}

async fn send(ws: &mut Ws, frame: Value) {
    ws.send(Message::Text(frame.to_string().into()))
        .await
        .unwrap();
}

/// The next frame of `kind`, skipping pings and any frame of another kind.
async fn next(ws: &mut Ws, kind: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await.unwrap().unwrap() {
                Message::Text(t) => {
                    let frame: Value = serde_json::from_str(t.as_str()).unwrap();
                    if frame["type"] == kind {
                        return frame;
                    }
                }
                Message::Close(c) => panic!("closed while waiting for {kind}: {c:?}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {kind} frame"))
}

async fn join(ws: &mut Ws, device: &str, name: &str) -> Value {
    send(ws, json!({ "type": "Join", "id": "j", "data": { "deviceId": device, "tabId": "tab-1", "name": name } })).await;
    // A connection is in its room's group from the upgrade on (as in RemoteHub.OnConnectedAsync),
    // so broadcasts from earlier joins can arrive before the reply.
    loop {
        let room = next(ws, "Room").await;
        if room["id"] == "j" {
            return room;
        }
    }
}

fn snapshot(seq: i64, state: &str) -> Value {
    json!({
        "v": 1, "seq": seq, "deviceId": "claimed", "deviceName": "claimed",
        "track": { "fileId": "file-1", "title": "Track", "playlistUuid": null, "isWav": false, "duration": 300.0 },
        "state": state, "position": 12.5, "continuous": false, "previewActive": false, "preview": null,
        "queuePosition": 0, "queueCount": 1, "castDeviceName": null, "needsSignIn": false
    })
}

#[tokio::test]
async fn two_tabs_publish_and_command_each_other() {
    let addr = serve().await;
    let origin = format!("http://{addr}");
    let mut player = connect(&addr, &mint(&addr).await, &origin).await.unwrap();
    let mut remote = connect(&addr, &mint(&addr).await, &origin).await.unwrap();

    let room = join(&mut player, "dev-player", "Laptop").await;
    assert_eq!(room["data"]["devices"].as_array().unwrap().len(), 1);
    let room = join(&mut remote, "dev-remote", "Phone").await;
    assert_eq!(room["data"]["devices"].as_array().unwrap().len(), 2);
    let heard = next(&mut player, "Room").await; // the player hears the phone join
    assert_eq!(heard["data"]["devices"].as_array().unwrap().len(), 2);
    // Only the reply to Join names the receiver's own connection; broadcasts don't.
    let me = room["data"]["connectionId"].as_str().unwrap().to_owned();
    assert!(
        room["data"]["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["connectionId"] == me.as_str())
    );
    assert!(heard["data"].get("connectionId").is_none());

    // Nobody plays yet: a command has no target.
    send(
        &mut remote,
        json!({ "type": "Send", "id": "s0", "data": { "commandId": "c0", "kind": "pause" } }),
    )
    .await;
    let result = next(&mut remote, "Result").await;
    assert_eq!(
        result["data"],
        json!({ "commandId": "c0", "ok": false, "reason": "no-player" })
    );

    // The first Playing publish takes the active role: everyone gets the room.
    send(
        &mut player,
        json!({ "type": "Publish", "data": snapshot(1, "Playing") }),
    )
    .await;
    let room = next(&mut remote, "Room").await;
    let active = room["data"]["activeConnectionId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(room["data"]["snapshot"]["deviceId"], "dev-player"); // the connection's, not the payload's
    next(&mut player, "Room").await;

    // Later publishes from the active player go to the others as Snapshot.
    send(
        &mut player,
        json!({ "type": "Publish", "data": snapshot(2, "Playing") }),
    )
    .await;
    let snap = next(&mut remote, "Snapshot").await;
    assert_eq!(snap["data"]["connectionId"], active.as_str());
    assert_eq!(snap["data"]["snapshot"]["seq"], 2);
    assert_eq!(snap["data"]["snapshot"]["deviceName"], "Laptop");

    // Send → Command to the player → its Result back to the sender under the sender's id.
    send(&mut remote, json!({ "type": "Send", "id": "s1", "data": { "commandId": "c1", "kind": "seek", "seconds": 42.0 } }))
        .await;
    let command = next(&mut player, "Command").await;
    assert_eq!(command["data"]["commandId"], "c1");
    assert_eq!(command["data"]["kind"], "seek");
    assert_eq!(command["data"]["seconds"], 42.0);
    let invocation = command["id"].as_str().unwrap().to_owned();
    send(&mut player, json!({ "type": "Result", "id": invocation, "data": { "commandId": "c1", "ok": true, "reason": null } }))
        .await;
    let result = next(&mut remote, "Result").await;
    assert_eq!(result["id"], "s1");
    assert_eq!(
        result["data"],
        json!({ "commandId": "c1", "ok": true, "reason": null })
    );

    // Bad input is an Error frame, and the connection stays.
    send(
        &mut remote,
        json!({ "type": "Send", "id": "s2", "data": { "commandId": "c2", "kind": "explode" } }),
    )
    .await;
    let result = next(&mut remote, "Result").await;
    assert_eq!(result["data"]["reason"], "unknown-command");
    // A keepalive Ping is taken silently: the next Error is the bad Publish's, not the Ping's.
    send(
        &mut remote,
        json!({ "type": "Ping", "id": "k", "data": {} }),
    )
    .await;
    send(
        &mut remote,
        json!({ "type": "Publish", "id": "p", "data": { "v": 1, "token": "x" } }),
    )
    .await;
    let error = next(&mut remote, "Error").await;
    assert_eq!(error["id"], "p");

    // The player leaves: the phone hears the room without it.
    player.close(None).await.unwrap();
    let room = next(&mut remote, "Room").await;
    assert_eq!(room["data"]["devices"].as_array().unwrap().len(), 1);
    assert_eq!(room["data"]["activeConnectionId"], Value::Null);
}

#[tokio::test]
async fn a_first_frame_that_is_not_join_closes_with_4400() {
    let addr = serve().await;
    let mut ws = connect(&addr, &mint(&addr).await, &format!("http://{addr}"))
        .await
        .unwrap();
    send(
        &mut ws,
        json!({ "type": "Publish", "data": snapshot(1, "Playing") }),
    )
    .await;
    let close = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(c))) => return c,
                Some(Ok(_)) => {}
                other => panic!("{other:?}"),
            }
        }
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(u16::from(close.code), 4400);
}

#[tokio::test]
async fn the_hub_needs_a_valid_ticket_and_our_origin() {
    let addr = serve().await;
    let origin = format!("http://{addr}");
    let status = |e: WsError| match e {
        WsError::Http(r) => r.status().as_u16(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        status(connect(&addr, "forged.ticket", &origin).await.unwrap_err()),
        401
    );
    let good = mint(&addr).await;
    assert_eq!(
        status(
            connect(&addr, &good, "https://evil.example")
                .await
                .unwrap_err()
        ),
        403
    );
}

#[tokio::test]
async fn tickets_go_only_to_the_allowlisted_user_on_our_origin() {
    let addr = serve().await;
    let origin = format!("http://{addr}");
    assert_eq!(
        ticket(&addr, "other-user-token", Some(&origin))
            .await
            .status(),
        401
    );
    assert_eq!(
        ticket(&addr, "fixture-access-token", Some("https://evil.example"))
            .await
            .status(),
        403
    );
    assert_eq!(
        ticket(&addr, "fixture-access-token", None).await.status(),
        403
    );
}
