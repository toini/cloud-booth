//! `Components/PlayerBar.razor`: the same buttons drive this browser, its TV, or
//! (as a remote, ADR 20261018-63 §4.1) another device of the same account.

use dioxus::prelude::*;
use tgd_core::models::track_time;

use crate::components::mixer::MixerControls;
use crate::components::waveform::Waveform;
use crate::notify;
use crate::services::memory;
use crate::services::player::{self, BufferStatus, PlaybackState, RowRef};

fn buffer_title(b: &BufferStatus) -> String {
    match b.state.as_str() {
        "cached" => "Downloaded: plays without network".to_owned(),
        "downloading" => format!(
            "Downloading for offline play: {}%",
            (b.fraction * 100.0) as i32
        ),
        _ => "Streaming (too large to keep on this device)".to_owned(),
    }
}

fn source_name(source: &str) -> &str {
    if source == "bandcamp" {
        "Bandcamp"
    } else {
        source
    }
}

/// `ToString("0.#", InvariantCulture)`.
fn one_decimal(v: f64) -> String {
    let rounded = (v * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0}")
    } else {
        format!("{rounded:.1}")
    }
}

#[component]
pub fn PlayerBar() -> Element {
    use_hook(player::load_preferences);
    // After the first render: restoring awaits Drive, and the bar should not
    // hold up the first paint of the page for it.
    use_effect(|| {
        spawn(memory::restore());
    });

    notify::watch_player();
    let preview = player::preview_active();
    let Some(_) = player::current_file_id().or_else(|| preview.then(String::new)) else {
        return rsx! {};
    };

    let state = player::state();
    let playing = state == PlaybackState::Playing;
    let has_queue = player::has_queue();
    let buffer = player::buffer();
    let current_id = player::current_file_id();
    let file = player::current_file().filter(|f| Some(&f.drive_file_id) == current_id.as_ref());
    let range = player::current_range();
    let duration = player::duration();
    let time = player::current_time();
    let fraction = if duration > 0.0 {
        (time / duration).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let play_label = if playing { "Pause" } else { "Play" };
    let is_remote = player::is_remote();
    let casting = player::is_casting();
    let remote_problem = if player::remote_needs_sign_in() {
        Some("it needs you to sign in again there")
    } else if player::remote_blocked() {
        Some("it needs a click there before it can play")
    } else {
        None
    };
    let bar_class = format!(
        "player-bar {} {}",
        if preview { "previewing" } else { "" },
        if is_remote { "remote" } else { "" }
    );

    rsx! {
        div {
            class: "{bar_class}",
            "data-remote": if is_remote { "true" } else { "false" },
            role: "region",
            aria_label: "Now playing",
            if is_remote {
                // The Spotify-style strip: this bar is a remote for another device.
                div {
                    class: if remote_problem.is_some() { "player-remote-strip warning" } else { "player-remote-strip " },
                    "data-remote-strip": "",
                    role: "status",
                    span { aria_hidden: "true", "▶" }
                    " Playing on "
                    strong { "data-remote-device": "", {player::remote_device_name().unwrap_or_default()} }
                    if let Some(tv) = player::remote_cast_device_name() {
                        span { class: "player-remote-cast", " → {tv}" }
                    }
                    if let Some(problem) = remote_problem {
                        span { class: "player-remote-problem", "data-remote-problem": "", " · {problem}" }
                    }
                }
            }
            div { class: "player-transport",
                button {
                    class: "player-step",
                    title: "Previous track",
                    aria_label: "Previous track",
                    disabled: !has_queue,
                    onclick: move |_| {
                        spawn(player::previous());
                    },
                    "⏮"
                }
                button {
                    class: if playing { "player-toggle playing" } else { "player-toggle " },
                    title: play_label,
                    aria_label: play_label,
                    onclick: crate::platform::on_ui(move |_| {
                        if player::state() == PlaybackState::Playing {
                            player::pause();
                        } else {
                            spawn(player::resume());
                        }
                    }),
                    if state == PlaybackState::Loading {
                        span { class: "spinner", aria_hidden: "true" }
                    } else {
                        span { aria_hidden: "true", if playing { "❚❚" } else { "▶" } }
                    }
                }
                button {
                    class: "player-step",
                    title: "Next track",
                    aria_label: "Next track",
                    disabled: !has_queue,
                    onclick: move |_| {
                        spawn(player::next());
                    },
                    "⏭"
                }
            }

            div { class: "player-body",
                if let Some(notes) = buffer.clone().filter(|n| n.next_ready || !n.network.is_empty()) {
                    // Floats right of the title, so the title line keeps its height.
                    div { class: "player-buffer-notes",
                        if !notes.network.is_empty() {
                            span {
                                class: "player-net",
                                "data-network-status": "{notes.network}",
                                role: "status",
                                if notes.network == "reconnecting" {
                                    "Buffering, reconnecting…"
                                } else {
                                    "Buffering…"
                                }
                            }
                        }
                        if notes.next_ready {
                            span {
                                class: "player-next-ready",
                                "data-next-ready": "",
                                title: "The next track is downloaded and plays without network",
                                "Next ✓ offline"
                            }
                        }
                    }
                }
                div { class: "player-title",
                    if preview {
                        span {
                            class: "player-preview-chip",
                            "data-preview-chip": "",
                            title: "Gig preview: each track plays from its load cue to the end of its last loop",
                            "PREVIEW · {player::queue_position()}/{player::queue_count()}"
                        }
                    } else if let Some(why) = player::preview_stopped_reason() {
                        // Preview never just vanishes: when it ends on its own, say why.
                        span {
                            class: "player-preview-stopped",
                            "data-preview-stopped": "",
                            role: "status",
                            "Preview stopped: {why}"
                        }
                    }
                    {player::current_title().unwrap_or_else(|| "…".to_owned())}
                    if casting {
                        span { class: "player-output",
                            "▶ {player::cast_device_name().unwrap_or_else(|| \"TV\".to_owned())}"
                        }
                    }
                    if let Some(ext) = file.as_ref().and_then(|f| f.external.clone()) {
                        span {
                            class: "player-output",
                            "data-player-source": "{ext.source}",
                            title: "A Discover preview, streamed from {source_name(&ext.source)}",
                            "{source_name(&ext.source)}"
                            if let Some(label) = ext.label {
                                " · {label}"
                            }
                        }
                    }
                    if let Some(range) = range.clone().filter(|_| preview) {
                        span {
                            class: "player-preview-range",
                            "data-preview-range": "",
                            "data-start": "{range.start}",
                            "data-end": range.end.map(|e| e.to_string()).unwrap_or_default(),
                            "{range.describe()}"
                        }
                    }
                }

                if let Some(file) = file.filter(|f| f.can_waveform()) {
                    Waveform {
                        file: RowRef(file),
                        url: player::current_url(),
                        casting,
                        range: if preview { range.clone() } else { None },
                    }
                } else {
                    input {
                        class: "player-seek",
                        r#type: "range",
                        min: "0",
                        max: "1000",
                        step: "1",
                        value: "{(fraction * 1000.0) as i32}",
                        aria_label: "Seek",
                        onchange: crate::platform::on_ui(move |e: Event<FormData>| {
                            if let Ok(thousandths) = e.value().parse::<f64>() {
                                let d = player::duration();
                                if d > 0.0 {
                                    player::seek(thousandths / 1000.0 * d);
                                }
                            }
                        }),
                    }
                }
                if let Some(buffer) = buffer.filter(|b| b.state != "none") {
                    // How much of the track is on this device: full means it
                    // plays without network.
                    div {
                        class: "player-buffer",
                        "data-buffer-state": "{buffer.state}",
                        "data-buffer-percent": "{(buffer.fraction * 100.0) as i32}",
                        title: "{buffer_title(&buffer)}",
                        div {
                            class: "player-buffer-fill",
                            style: "width: {one_decimal(buffer.fraction * 100.0)}%",
                        }
                    }
                }
            }

            if player::needs_sign_in() {
                div { class: "player-signin", role: "alert", "data-player-signin": "",
                    span { "Paused — your Google session expired." }
                    button {
                        class: "player-signin-button",
                        "data-player-signin-button": "",
                        onclick: move |_| {
                            spawn(player::sign_in_to_continue());
                        },
                        "Sign in again to continue"
                    }
                }
            }

            div { class: "player-time",
                span { "{track_time::position(time)}" }
                span { class: "player-time-sep", "/" }
                span { "{track_time::format(Some(duration))}" }
            }

            div { class: "player-modes",
                MixerControls {}
                label {
                    class: "player-continuous",
                    title: "When a track ends, play the next row in the table",
                    input {
                        r#type: "checkbox",
                        checked: player::continuous_play(),
                        "data-continuous-play": "",
                        disabled: is_remote,
                        onchange: crate::platform::on_ui(move |e: Event<FormData>| player::set_continuous_play(e.checked())),
                    }
                    "Continuous"
                }
                if preview && !is_remote {
                    button {
                        class: "player-preview-stop",
                        "data-stop-preview": "",
                        onclick: crate::platform::on_ui(move |_| player::stop_preview()),
                        "✕ Stop preview"
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_dotnet_zero_point_hash() {
        assert_eq!(one_decimal(50.0), "50");
        assert_eq!(one_decimal(12.345), "12.3");
        assert_eq!(one_decimal(99.96), "100");
    }
}
