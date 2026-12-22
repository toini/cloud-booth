//! `Components/AudioTrack.razor`: a playlist row's play button.

use dioxus::prelude::*;

use crate::notify;
use crate::services::player::{self, RowRef};

#[component]
pub fn AudioTrack(file: RowRef, token: Option<String>) -> Element {
    // The player changes every second while anything plays (the progress), and
    // a playlist has a button per row: re-render only the ones whose own state
    // moved.
    let watched = file.clone();
    let state = use_memo(use_reactive!(|watched| {
        notify::watch_player();
        if player::is_loading(&watched.0) {
            "loading"
        } else if player::is_playing(&watched.0) {
            "playing"
        } else {
            "idle"
        }
    }));
    let state = state();
    let row = file.0.clone();
    let verb = if state == "playing" { "Pause" } else { "Play" };
    let title = row
        .track
        .as_ref()
        .and_then(|t| t.title.clone())
        .unwrap_or_default();
    let label = format!("{verb} {title}");
    let disabled = row.drive_file_id.is_empty();

    let toggle = move |_| {
        let row = file.0.clone();
        if row.drive_file_id.is_empty() || token.as_deref().is_none_or(str::is_empty) {
            return;
        }
        // The service derives url/title/format from the entry.
        spawn(async move { player::toggle(row).await });
    };

    rsx! {
        button {
            class: "play-button {state}",
            "data-drive-file-id": "{row.drive_file_id}",
            "data-state": state,
            title: "{label}",
            aria_label: "{label}",
            onclick: crate::platform::on_ui(toggle),
            disabled,
            if state == "loading" {
                span { class: "play-icon spinner", aria_hidden: "true" }
            } else if state == "playing" {
                span { class: "play-icon", aria_hidden: "true", "❚❚" }
            } else {
                span { class: "play-icon", aria_hidden: "true", "▶" }
            }
        }
    }
}
