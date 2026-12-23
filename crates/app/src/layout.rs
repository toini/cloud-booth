//! `Layout/MainLayout.razor` and `MinimalLayout.razor`.
//!
//! Two sidebar modes, split at 1000px:
//! - wide: the sidebar sits beside the content; « hides it, ☰ brings it back,
//!   and that choice is remembered.
//! - narrow (a tablet in portrait): it starts hidden and opens as a drawer over
//!   the content, closed by the backdrop, Esc, « or picking a playlist.
//!
//! The buttons say "sidebar", not "playlists": a button named "…play…" is taken
//! for a track's play button by anything that looks for one.
//!
//! Every element this component renders itself carries `b-layout`, which
//! `css/main-layout.css` is scoped to, as Blazor's CSS isolation scoped it.

use dioxus::prelude::*;
use tgd_core::discover::genres;

use crate::browser;
use crate::components::error_banner::ErrorBanner;
use crate::components::folder_tree::FolderTree;
use crate::components::player_bar::PlayerBar;
use crate::components::search_link::SearchLink;
use crate::components::shell::{CastBar, CastButton, CrateNav, RemoteToggle};
use crate::components::spotify_nav::SpotifyNav;
use crate::notify;
use crate::router::{self, NavLink};
use crate::services::{auth, layout, spotify};

const COLLAPSED_KEY: &str = "sidebar-collapsed:v1";

#[component]
pub fn MainLayout(children: Element) -> Element {
    // Read synchronously so the first render already has the right layout.
    let mut collapsed = use_signal(|| browser::local_get(COLLAPSED_KEY).as_deref() == Some("1"));
    let mut drawer_open = use_signal(|| false);
    let mut narrow = use_signal(layout::is_narrow);
    let mut focus_sidebar = use_signal(|| false);
    let mut focus_toggle = use_signal(|| false);

    use_hook(move || {
        layout::watch(
            move |is_narrow| {
                let (mut narrow, mut drawer_open) = (narrow, drawer_open);
                narrow.set(is_narrow);
                drawer_open.set(false);
            },
            move || {
                let (mut drawer_open, mut focus_toggle) = (drawer_open, focus_toggle);
                if *drawer_open.peek() {
                    drawer_open.set(false);
                    focus_toggle.set(true);
                }
            },
        );
    });

    // Picking a playlist in the drawer means the user is done with it.
    use_effect(move || {
        if let Some(r) = notify::revisions() {
            let _ = (r.route)();
        }
        if *drawer_open.peek() {
            drawer_open.set(false);
        }
    });

    #[cfg(not(target_arch = "wasm32"))]
    use_effect(move || crate::platform::native::drawer_opened(drawer_open()));
    use_effect(move || {
        if focus_sidebar() {
            focus_sidebar.set(false);
            layout::focus_into("app-sidebar");
        }
    });
    use_effect(move || {
        if focus_toggle() {
            // After the render: on a wide screen the toggle only now exists visibly.
            focus_toggle.set(false);
            browser::focus_selector(".sidebar-toggle");
        }
    });

    let mut set_collapsed = move |value: bool| {
        collapsed.set(value);
        browser::local_set(COLLAPSED_KEY, if value { "1" } else { "0" });
    };

    let toggle = move |_| {
        let is_narrow = layout::is_narrow();
        narrow.set(is_narrow);
        if is_narrow {
            let open = !drawer_open();
            drawer_open.set(open);
            focus_sidebar.set(open);
        } else {
            set_collapsed(!collapsed());
        }
    };

    let hide_sidebar = move |_| {
        let is_narrow = layout::is_narrow();
        narrow.set(is_narrow);
        if is_narrow {
            drawer_open.set(false);
        } else {
            set_collapsed(true);
        }
        focus_toggle.set(true);
    };

    let close_drawer = move |_| {
        drawer_open.set(false);
        focus_toggle.set(true);
    };

    let sign_out = move |_| {
        crate::platform::spawn(async {
            spotify::sign_out().await;
            auth::log_out().await;
            router::force_load("/login");
        });
    };

    let sidebar_visible = if narrow() {
        drawer_open()
    } else {
        !collapsed()
    };
    let page_class = format!(
        "page {} {}",
        if collapsed() { "sidebar-collapsed" } else { "" },
        if drawer_open() { "drawer-open" } else { "" }
    );
    let visible_label = if sidebar_visible {
        "Hide sidebar"
    } else {
        "Show sidebar"
    };

    rsx! {
        div { class: "{page_class}", "b-layout": "",
            aside {
                id: "app-sidebar",
                class: "sidebar",
                aria_label: "Playlists",
                tabindex: "-1",
                "b-layout": "",
                div { class: "sidebar-head", "b-layout": "",
                    a { class: "traktor-logo", href: "/music", "b-layout": "",
                        h4 { "b-layout": "", "CLOUD BOOTH" }
                        small { "b-layout": "", "Google Drive" }
                    }
                    button {
                        r#type: "button",
                        class: "sidebar-close",
                        "data-sidebar-close": "",
                        aria_controls: "app-sidebar",
                        aria_expanded: "true",
                        aria_label: "Hide sidebar",
                        title: "Hide sidebar",
                        "b-layout": "",
                        onclick: crate::platform::on_ui(hide_sidebar),
                        span { aria_hidden: "true", "b-layout": "", "«" }
                    }
                }
                // Track discovery (ADR 20261025-54): one entry per genre, above the playlists.
                nav { class: "discover-nav", aria_label: "Discover", "b-layout": "",
                    span { class: "discover-nav-title", "b-layout": "", "Discover" }
                    for genre in genres::ALL {
                        NavLink {
                            key: "{genre}",
                            class: "discover-nav-link",
                            href: format!("discover/{genre}"),
                            prefix: true,
                            title: genres::name(genre).to_owned(),
                            "data-discover-genre": genre,
                            "{genre}"
                        }
                    }
                }
                CrateNav {}
                FolderTree {}
                // A section of its own, after the collection (ADR 20261222-46 §5).
                SpotifyNav {}
            }

            if drawer_open() {
                div {
                    class: "sidebar-backdrop",
                    "data-sidebar-backdrop": "",
                    "b-layout": "",
                    onclick: crate::platform::on_ui(close_drawer),
                }
            }

            main { "b-layout": "",
                div { class: "top-row px-4", "b-layout": "",
                    button {
                        r#type: "button",
                        class: "sidebar-toggle",
                        "data-sidebar-toggle": "",
                        aria_controls: "app-sidebar",
                        aria_expanded: if sidebar_visible { "true" } else { "false" },
                        aria_label: visible_label,
                        title: visible_label,
                        "b-layout": "",
                        onclick: crate::platform::on_ui(toggle),
                        span { aria_hidden: "true", "b-layout": "", "☰" }
                    }
                    div { class: "top-row-brand", "b-layout": "",
                        // Only shown while the sidebar (and its wordmark) is out of view.
                        a { class: "top-brand-logo", href: "/music", "b-layout": "", "CLOUD BOOTH" }
                        span { class: "brand-text", "b-layout": "", "Music Collection" }
                    }
                    SearchLink {}
                    RemoteToggle {}
                    CastButton {}
                    button { class: "link-button", "b-layout": "", onclick: crate::platform::on_ui(sign_out), "Sign out" }
                }

                CastBar {}
                ErrorBanner {}

                article { class: "content px-4", "b-layout": "", {children} }

                PlayerBar {}
            }
        }
    }
}

#[component]
pub fn MinimalLayout(children: Element) -> Element {
    rsx! {
        ErrorBanner {}
        main { {children} }
    }
}
