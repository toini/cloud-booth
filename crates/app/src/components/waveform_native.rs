//! `Components/Waveform.razor` on Android: the same `.waveform` box, drawn in Rust as SVG, because
//! `waveform.js` (wavesurfer) follows a media element and Android plays through the Media3 service.
//!
//! It shows the cue markers, the preview range and the playhead, and a tap seeks. The amplitude picture
//! (peaks) is not drawn yet: the box says so ("Markers only"), as the web one does while casting.

use std::rc::Rc;

use dioxus::prelude::*;
use tgd_core::models::PreviewRange;
use tgd_core::models::cue_markers::markers_for;

use crate::notify;
use crate::services::player::{self, RowRef};

#[component]
pub fn Waveform(
    file: RowRef,
    url: Option<String>,
    #[props(default)] casting: bool,
    range: Option<PreviewRange>,
) -> Element {
    let _ = (&url, casting);
    notify::watch_player();
    let mut width = use_signal(|| 0.0_f64);
    let markers = use_memo(use_reactive!(|file| markers_for(file.0.track.as_ref())));

    let duration = if player::duration() > 0.0 {
        player::duration()
    } else {
        file.0.playtime_float().unwrap_or(0.0)
    };
    let pct = move |t: f64| {
        if duration > 0.0 {
            (t / duration * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    };
    let position = pct(player::current_time());
    let (range_start, range_end) = range
        .as_ref()
        .map_or((None, None), |r| (Some(pct(r.start)), r.end.map(pct)));

    let entry = Rc::clone(&file.0);
    let seek = move |e: MouseEvent| {
        let w = width();
        if w <= 0.0 || duration <= 0.0 || entry.drive_file_id.is_empty() {
            return;
        }
        let x = e.element_coordinates().x;
        player::seek((x / w).clamp(0.0, 1.0) * duration);
    };

    rsx! {
        div {
            class: "waveform",
            "data-waveform-source": "none",
            "data-waveform-state": "ready",
            div {
                class: "waveform-canvas",
                onmounted: move |e| async move {
                    if let Ok(rect) = e.get_client_rect().await {
                        width.set(rect.width());
                    }
                },
                onresize: move |e| {
                    if let Ok(size) = e.get_border_box_size() {
                        width.set(size.width);
                    }
                },
                onclick: crate::platform::on_ui(seek),
                svg {
                    width: "100%",
                    height: "100%",
                    view_box: "0 0 100 10",
                    preserve_aspect_ratio: "none",
                    "aria-hidden": "true",
                    rect { x: "0", y: "4.6", width: "100", height: "0.8", fill: "rgba(255,255,255,0.25)" }
                    if let Some(start) = range_start {
                        rect {
                            x: "{start}",
                            y: "0",
                            width: "{range_end.unwrap_or(100.0) - start}",
                            height: "10",
                            fill: "rgba(255,255,255,0.08)",
                        }
                    }
                    rect { x: "0", y: "4.6", width: "{position}", height: "0.8", fill: "var(--accent, #4fc3f7)" }
                    for m in markers.read().iter() {
                        if let Some(end) = m.end {
                            rect {
                                x: "{pct(m.start)}",
                                y: "0",
                                width: "{(pct(end) - pct(m.start)).max(0.2)}",
                                height: "10",
                                fill: "rgba(76,175,80,0.3)",
                            }
                        } else {
                            rect {
                                x: "{pct(m.start)}",
                                y: "0",
                                width: "0.3",
                                height: "10",
                                fill: if m.kind == "load" { "#ffb300" } else { "#4caf50" },
                            }
                        }
                    }
                    rect { x: "{position}", y: "0", width: "0.3", height: "10", fill: "#fff" }
                }
            }
            div { class: "waveform-status", "Markers only" }
        }
    }
}
