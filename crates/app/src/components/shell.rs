//! Wave-2 stand-ins for the layout's Cast and remote-control pieces, rendering
//! the markup the .NET components show when the feature is off or unavailable.

use dioxus::prelude::*;

/// `CastButton.razor` with no Cast SDK: the "unavailable" state.
#[component]
pub fn CastButton() -> Element {
    let label = "Casting needs Chrome or Edge on this device";
    rsx! {
        button {
            class: "cast-button unavailable",
            "data-cast-state": "unavailable",
            title: label,
            aria_label: label,
            svg { view_box: "0 0 24 24", "aria-hidden": "true",
                path { d: "M1 18v3h3c0-1.66-1.34-3-3-3zm0-4v2c2.76 0 5 2.24 5 5h2c0-3.87-3.13-7-7-7zm0-4v2c4.42 0 8 3.58 8 8h2c0-5.52-4.48-10-10-10zm20-7H3c-1.1 0-2 .9-2 2v3h2V5h18v14h-7v2h7c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2z" }
            }
        }
    }
}

/// `RemoteToggle.razor`, switched off.
#[component]
pub fn RemoteToggle() -> Element {
    rsx! {
        button {
            class: "remote-toggle off ",
            "data-remote-toggle": "",
            "data-remote-connected": "false",
            aria_pressed: "false",
            title: "Remote control is off. Switch it on to control this browser from another device signed in to the same Google account, or to control another device from here.",
            span { aria_hidden: "true", "📱" }
            span { class: "remote-toggle-label", "Remote off" }
        }
    }
}

/// `CastBar.razor`: only shown while casting.
#[component]
pub fn CastBar() -> Element {
    rsx! {}
}

/// `CrateNav.razor`: the crates under each Discover genre in the sidebar
/// (ADR 20261025-54, "Crates"): P › Looney Boon Hug Halloween 2026. Shown once
/// Discover has read the log; the sidebar never loads it on its own.
#[component]
pub fn CrateNav() -> Element {
    crate::notify::watch_crates();
    let all: Vec<tgd_core::discover::crates::Crate> = tgd_core::discover::genres::ALL
        .iter()
        .flat_map(|g| crate::services::crates::crates_of(g))
        .collect();
    if all.is_empty() {
        return rsx! {};
    }
    rsx! {
        nav { class: "crate-nav", aria_label: "Discover lists",
            for c in all {
                crate::router::NavLink {
                    key: "{c.id}",
                    class: "crate-nav-link".to_owned(),
                    href: format!("discover/{}/list/{}", c.genre, c.id),
                    prefix: true,
                    title: c.note.clone(),
                    "data-crate-nav": "{c.id}",
                    span { class: "crate-nav-genre", "{c.genre} ›" }
                    " {c.name}"
                }
            }
        }
    }
}
