//! The `/login` page on Android, in the web login card's markup (`pages/login.rs`). Signing in is pairing from a
//! signed-in browser (ADR 20261220-52, amendment 2026-12-21): the card shows a code and a QR code of the website's
//! approve page and polls until it is approved. Debug builds also offer the development sign-in: a Development
//! server with `RemoteAuth__FakeUsers`, and optionally the e2e Drive stand-in.

use std::time::Duration;

use dioxus::prelude::*;

use super::bridge;
use crate::platform::native as platform;
use crate::{browser, router};

#[component]
pub fn SignInPage() -> Element {
    use_hook(|| browser::set_title("Sign in · Cloud Booth"));
    let debug = use_hook(bridge::is_debug_build);
    // `adb reverse tcp:8080 tcp:8080` and `tcp:5390` make the host's server and fake Drive these.
    let mut server = use_signal(|| "http://127.0.0.1:8080".to_owned());
    let mut token = use_signal(String::new);
    let mut drive = use_signal(|| "http://127.0.0.1:5390".to_owned());
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut pairing = use_signal(|| None::<bridge::Pairing>);
    // Bumped by every new pairing, so the poll loop of an older one stops.
    let mut generation = use_signal(|| 0u64);
    let expired = router::query("expired").is_some_and(|v| !v.is_empty());

    let mut pair = move |target: String, fake_drive: String| {
        if busy() {
            return;
        }
        busy.set(true);
        status.set("Getting a code…".to_owned());
        let this = generation() + 1;
        generation.set(this);
        spawn(async move {
            let started = bridge::start_pairing(target, fake_drive).await;
            busy.set(false);
            if !started.ok {
                status.set(format!("Could not get a code. {}", started.message));
                return;
            }
            let every = Duration::from_secs(started.interval.max(1));
            status.set("Waiting for the website…".to_owned());
            pairing.set(Some(started));
            loop {
                platform::sleep(every).await;
                if generation() != this {
                    return;
                }
                let polled = bridge::poll_pairing().await;
                match polled.status.as_str() {
                    "signed_in" => {
                        pairing.set(None);
                        status.set(polled.message);
                        signed_in().await;
                        return;
                    }
                    "expired" => {
                        pairing.set(None);
                        status.set("The code expired. Press Sign in for a new one.".to_owned());
                        return;
                    }
                    // Pending, or a network blip: keep polling until the code expires.
                    _ => {}
                }
            }
        });
    };

    let submit = move |_| {
        if busy() {
            return;
        }
        busy.set(true);
        status.set("Signing in…".to_owned());
        *generation.write() += 1;
        pairing.set(None);
        spawn(async move {
            let reply = bridge::sign_in_for_development(server(), token(), drive()).await;
            busy.set(false);
            status.set(reply.message.clone());
            if reply.ok {
                signed_in().await;
            }
        });
    };

    rsx! {
        div { class: "login-shell",
            div { class: "login-card",
                div { class: "login-brand",
                    span { class: "login-logo", "CLOUD BOOTH" }
                    span { class: "login-sub", "Traktor · Google Drive" }
                }
                p { class: "login-lead", "Plays your Traktor collection from Google Drive." }
                if expired {
                    p { class: "login-notice", role: "status",
                        "Your session expired. Please sign in again."
                    }
                }
                button {
                    class: "btn btn-primary btn-pair",
                    "aria-disabled": busy(),
                    onclick: move |_| pair(String::new(), String::new()),
                    "Sign in"
                }
                if let Some(p) = pairing() {
                    div { class: "pairing",
                        div { class: "pair-code", "{p.code}" }
                        QrCode { rows: p.qr.clone() }
                        p { class: "login-scope",
                            "On your phone or computer, scan the code or open {page(&p.url)} and enter the code. "
                            "Sign in on the website first if it asks."
                        }
                    }
                } else {
                    p { class: "login-scope",
                        "You sign in on the website, from your phone or computer: this screen shows a code to approve there."
                    }
                }
                if debug {
                    // Folded, so the D-pad on a TV passes it instead of landing in a field (which opens the keyboard).
                    details { class: "dev-sign-in",
                        summary { "Development sign-in" }
                        label { "Server URL"
                            input {
                                class: "form-control",
                                r#type: "url",
                                value: "{server}",
                                oninput: move |e| server.set(e.value()),
                            }
                        }
                        label { "Access token (RemoteAuth__FakeUsers)"
                            input {
                                class: "form-control",
                                r#type: "password",
                                value: "{token}",
                                oninput: move |e| token.set(e.value()),
                            }
                        }
                        label { "Drive API base (fake Drive, optional)"
                            input {
                                class: "form-control",
                                r#type: "url",
                                value: "{drive}",
                                oninput: move |e| drive.set(e.value()),
                            }
                        }
                        div { class: "dev-buttons",
                            button {
                                class: "btn btn-primary",
                                "aria-disabled": busy(),
                                onclick: crate::platform::on_ui(submit),
                                "Sign in"
                            }
                            button {
                                class: "btn btn-outline-light",
                                "aria-disabled": busy(),
                                onclick: move |_| pair(server(), drive()),
                                "Pair with this server"
                            }
                        }
                    }
                }
                p { class: "login-scope", role: "status", "{status}" }
            }
        }
    }
}

/// After either sign-in: the seam learns the server, and the page the sign-in interrupted comes back.
async fn signed_in() {
    super::configure_platform().await;
    let return_to = router::query("returnTo").filter(|r| !r.is_empty());
    router::replace(return_to.as_deref().unwrap_or("/music"));
}

/// The approve page without its query: what a person types.
fn page(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

/// QR rows (`1` dark) as an SVG with a four-module quiet zone.
#[component]
fn QrCode(rows: Vec<String>) -> Element {
    use std::fmt::Write;
    let size = rows.len() + 8;
    let mut path = String::new();
    for (y, row) in rows.iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            if c == '1' {
                let _ = write!(path, "M{} {}h1v1h-1z", x + 4, y + 4);
            }
        }
    }
    rsx! {
        svg {
            class: "qr",
            view_box: "0 0 {size} {size}",
            "shape-rendering": "crispEdges",
            rect { width: "{size}", height: "{size}", fill: "#fff" }
            path { d: "{path}", fill: "#000" }
        }
    }
}
