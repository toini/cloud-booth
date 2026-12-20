//! Discover is wave 2 of the port (ADR 20261220-17). The sidebar links to it,
//! so the route exists and says so.

use dioxus::prelude::*;

use crate::browser;

#[component]
pub fn Discover(rest: String) -> Element {
    use_hook(|| browser::set_title("Discover · Traktor"));
    let _ = rest;
    rsx! {
        div { class: "empty-state",
            h1 { "Discover" }
            p { "Discover is not in this build yet." }
        }
    }
}
