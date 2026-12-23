//! The way to the search from every page: drawn as a search box, on a phone in a row of its own under the header.
//! A link, not a field: a field in the header would keep a TV remote's Left and Right to itself.

use dioxus::prelude::*;

use crate::router;
use crate::services::search;

#[component]
pub fn SearchLink() -> Element {
    #[cfg(target_arch = "wasm32")]
    use_hook(search::install_shortcut);

    let class = if router::is_active(&router::use_route(), search::PATH, false) {
        "search-link active"
    } else {
        "search-link"
    };
    rsx! {
        a {
            href: search::PATH,
            class,
            title: "Search tracks and playlists",
            aria_label: "Search tracks and playlists",
            onclick: move |e: MouseEvent| {
                // A new tab is the browser's to open.
                if !e.modifiers().is_empty() {
                    return;
                }
                e.prevent_default();
                crate::platform::ui(search::open);
            },
            svg { view_box: "0 0 24 24", "aria-hidden": "true",
                path { d: "M15.5 14h-.79l-.28-.27A6.47 6.47 0 0 0 16 9.5 6.5 6.5 0 1 0 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z" }
            }
            span { class: "search-link-label", "Search tracks and playlists" }
        }
    }
}
