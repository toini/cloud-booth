//! The web UI (ADR 20261220-17): a port of the Blazor WASM client in
//! `TraktorGoogleDrive/`, keeping its DOM, CSS and storage keys, because the
//! Playwright suite in `tests/e2e` is the behaviour contract.
//!
//! On Android the same crate builds the phone, tablet and TV app: the same pages and services, reaching the
//! device through the platform seam (`platform/`) instead of the browser, framed by `android/mod.rs`.

use dioxus::prelude::*;

#[cfg(target_os = "android")]
mod android;
mod browser;
mod components;
mod http;
#[cfg(target_arch = "wasm32")]
mod js;
mod layout;
mod notify;
mod pages;
mod platform;
mod router;
mod services;

use router::Page;

#[cfg(target_os = "android")]
fn main() {
    android::launch();
}

#[cfg(target_arch = "wasm32")]
fn main() {
    // The JS modules first: the player and the caches are called from the
    // very first render.
    wasm_bindgen_futures::spawn_local(async {
        js::load_glue().await;
        dioxus::launch(App);
    });
}

/// The host build exists for `cargo test`; it has no window to show.
#[cfg(not(any(target_os = "android", target_arch = "wasm32")))]
fn main() {
    dioxus::launch(App);
}

/// `App.razor`: checks the token once, then routes. Whatever happens the check
/// must finish: a failure used to strand the app on "Checking authentication…".
#[component]
fn App() -> Element {
    let errors = use_signal(|| 0_u64);
    let player = use_signal(|| 0_u64);
    let collection = use_signal(|| 0_u64);
    let reload = use_signal(|| 0_u64);
    let cast = use_signal(|| 0_u64);
    let remote = use_signal(|| 0_u64);
    let route = use_signal(router::current_route);
    let discover = use_signal(|| 0_u64);
    let crates = use_signal(|| 0_u64);
    let spotify = use_signal(|| 0_u64);
    use_hook(move || {
        notify::install(notify::Revisions {
            errors,
            player,
            collection,
            reload,
            cast,
            remote,
            route,
            discover,
            crates,
            spotify,
        });
        router::install();
    });

    let mut token_checked = use_signal(|| false);
    use_hook(move || {
        spawn(async move {
            let on_login = router::current().to_ascii_lowercase().contains("/login");
            // None covers "never signed in" and "expired" alike.
            let token = services::auth::get_token().await;
            // Set before navigating, and unconditionally.
            token_checked.set(true);
            if token.is_none() && !on_login {
                let return_to = router::current();
                let return_to = return_to.trim_start_matches('/');
                if return_to.is_empty() {
                    router::navigate("/login");
                } else {
                    router::navigate(&format!(
                        "/login?returnTo={}",
                        browser::escape_data(&format!("/{return_to}"))
                    ));
                }
            }
        });
    });

    if !token_checked() {
        return rsx! {
            div { class: "app-booting", "Checking authentication…" }
        };
    }

    let page = router::parse(&router::use_route());
    #[cfg(target_os = "android")]
    if page == Page::Login {
        return rsx! {
            layout::MinimalLayout { android::sign_in::SignInPage {} }
        };
    }
    if page == Page::Login {
        return rsx! {
            layout::MinimalLayout { pages::login::Login {} }
        };
    }

    // One MainLayout for every other page, so it (the sidebar, the player bar
    // and its waveform) stays mounted across navigation, as Blazor's layout did.
    let body = match page {
        Page::Home | Page::Login => rsx! {
            pages::home::Home {}
        },
        Page::Music => rsx! {
            pages::music::Music {}
        },
        Page::Search => rsx! {
            pages::search::Search {}
        },
        Page::Playlist(uuid) => rsx! {
            pages::playlist::Playlist { uuid }
        },
        Page::Discover { genre, tab } => rsx! {
            pages::discover::Discover { genre, tab }
        },
        Page::Crate {
            genre,
            crate_id,
            tab,
        } => rsx! {
            pages::crate_page::CratePage { genre, crate_id, tab }
        },
        Page::Spotify => rsx! {
            pages::spotify::Connection {}
        },
        Page::SpotifyList(key) => rsx! {
            pages::spotify::List { key: "{key}", list: key }
        },
        Page::NotFound => rsx! {
            p { class: "state-message", "Sorry, nothing found." }
        },
    };
    rsx! {
        layout::MainLayout { {body} }
    }
}
