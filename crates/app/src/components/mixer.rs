//! Tempo, key lock and a 3-band EQ over the DJ engine (ADR 20261220-83 §4). Shown only while the engine plays:
//! `<audio>`, a TV and another device have none of it.

use dioxus::prelude::*;

use crate::notify;
use crate::services::audio::Mixer;
use crate::services::player;

/// The EQ sliders' lowest step kills the band.
const EQ_MIN: i32 = Mixer::KILL_DB;
const EQ_MAX: i32 = 6;
/// Tempo range in tenths of a percent: a turntable's ±8%, also the most a beat-match changes.
const TEMPO_RANGE: i32 = 80;

fn eq_text(db: i32) -> String {
    match db {
        EQ_MIN => "Kill".to_owned(),
        0 => "0 dB".to_owned(),
        _ => format!("{db:+} dB"),
    }
}

fn tempo_text(tenths: i32) -> String {
    if tenths == 0 {
        "0 %".to_owned()
    } else {
        format!("{:+.1} %", f64::from(tenths) / 10.0)
    }
}

/// The tempo the track sounds at, in BPM.
fn bpm_text(bpm: Option<f32>, tempo: f64) -> Option<String> {
    let bpm = bpm.filter(|b| *b > 0.0)?;
    Some(format!("{:.1} BPM", f64::from(bpm) * tempo))
}

#[component]
pub fn MixerControls() -> Element {
    let mut open = use_signal(|| false);
    notify::watch_player();
    let Some(tempo) = player::mixer_tempo() else {
        return rsx! {};
    };
    let mixer = player::mixer();
    let bpm = player::current_file().and_then(|f| f.track.as_ref()?.bpm);

    rsx! {
        div {
            class: "mixer",
            onkeydown: crate::platform::on_ui(move |e: KeyboardEvent| {
                if open() && e.key() == Key::Escape {
                    open.set(false);
                    crate::platform::focus_selector(".mixer-toggle");
                }
            }),
            button {
                r#type: "button",
                // Lit while anything is changed, so a killed band is not forgotten behind a closed panel.
                class: if mixer == Mixer::default() { "mixer-toggle" } else { "mixer-toggle changed" },
                aria_expanded: if open() { "true" } else { "false" },
                aria_controls: "mixer-panel",
                title: "Tempo and EQ",
                onclick: move |_| open.toggle(),
                "EQ · Tempo"
            }
            if open() {
                div { id: "mixer-panel", class: "mixer-panel", role: "group", aria_label: "Tempo and EQ",
                    for (name , value , set) in [
                        ("High", mixer.high, (|m, v| m.high = v) as fn(&mut Mixer, i32)),
                        ("Mid", mixer.mid, |m, v| m.mid = v),
                        ("Low", mixer.low, |m, v| m.low = v),
                    ]
                    {
                        Slider {
                            key: "{name}",
                            name,
                            text: eq_text(value),
                            value,
                            min: EQ_MIN,
                            max: EQ_MAX,
                            on_change: move |v| player::change_mixer(|m| set(m, v)),
                        }
                    }
                    Slider {
                        name: "Tempo",
                        text: tempo_text(mixer.tempo),
                        value: mixer.tempo,
                        min: -TEMPO_RANGE,
                        max: TEMPO_RANGE,
                        on_change: move |v| player::change_mixer(|m| m.tempo = v),
                    }
                    div { class: "mixer-foot",
                        label { title: "Keep the pitch when the tempo changes",
                            input {
                                r#type: "checkbox",
                                checked: mixer.key_lock,
                                "data-key-lock": "",
                                onchange: crate::platform::on_ui(move |e: Event<FormData>| {
                                    let on = e.checked();
                                    player::change_mixer(|m| m.key_lock = on);
                                }),
                            }
                            "Key lock"
                        }
                        if let Some(bpm) = bpm_text(bpm, tempo) {
                            span { class: "mixer-bpm", "data-mixer-bpm": "", "{bpm}" }
                        }
                        button {
                            r#type: "button",
                            class: "mixer-reset",
                            disabled: mixer == Mixer::default(),
                            onclick: crate::platform::on_ui(move |_| player::change_mixer(|m| *m = Mixer::default())),
                            "Reset"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Slider(
    name: &'static str,
    text: String,
    value: i32,
    min: i32,
    max: i32,
    on_change: EventHandler<i32>,
) -> Element {
    rsx! {
        label { class: "mixer-row",
            span { "{name}" }
            input {
                r#type: "range",
                min: "{min}",
                max: "{max}",
                step: "1",
                value: "{value}",
                aria_label: name,
                aria_valuetext: "{text}",
                oninput: crate::platform::on_ui(move |e: Event<FormData>| {
                    if let Ok(v) = e.value().parse() {
                        on_change.call(v);
                    }
                }),
            }
            output { "{text}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_the_controls_are_set_to() {
        assert_eq!(eq_text(EQ_MIN), "Kill");
        assert_eq!(eq_text(0), "0 dB");
        assert_eq!(eq_text(3), "+3 dB");
        assert_eq!(eq_text(-12), "-12 dB");
        assert_eq!(tempo_text(0), "0 %");
        assert_eq!(tempo_text(25), "+2.5 %");
        assert_eq!(tempo_text(-80), "-8.0 %");
        assert_eq!(bpm_text(Some(100.0), 1.025).as_deref(), Some("102.5 BPM"));
        assert_eq!(bpm_text(Some(0.0), 1.0), None);
        assert_eq!(bpm_text(None, 1.0), None);
    }
}
