//! The web UI (ADR 20261220-17): a port of the Blazor WASM client in
//! `TraktorGoogleDrive/`, keeping its DOM, CSS and storage keys, because the
//! Playwright suite in `tests/e2e` is the behaviour contract.
//!
//! On Android the same crate builds the phone, tablet and TV app from `android/` instead: the web modules
//! below are bound to wasm-bindgen and `web-sys`, which compile for Android but panic there, because the
//! Rust runs natively and the WebView is only the renderer. See `android/mod.rs`.

#[cfg(not(target_os = "android"))]
use dioxus::prelude::*;

#[cfg(target_os = "android")]
mod android;
#[cfg(not(target_os = "android"))]
mod browser;
#[cfg(not(target_os = "android"))]
mod components;
#[cfg(not(target_os = "android"))]
mod http;
#[cfg(not(target_os = "android"))]
mod js;
#[cfg(not(target_os = "android"))]
mod layout;
#[cfg(not(target_os = "android"))]
mod notify;
#[cfg(not(target_os = "android"))]
mod pages;
#[cfg(not(target_os = "android"))]
mod router;
#[cfg(not(target_os = "android"))]
mod services;

#[cfg(not(target_os = "android"))]
use router::Page;

#[cfg(target_os = "android")]
fn main() {
    android::launch();
}

#[cfg(not(target_os = "android"))]
fn main() {
    // The JS modules first: the player and the caches are called from the
    // very first render.
    wasm_bindgen_futures::spawn_local(async {
        js::load_glue().await;
        dioxus::launch(App);
    });
}

/// `App.razor`: checks the token once, then routes. Whatever happens the check
/// must finish: a failure used to strand the app on "Checking authentication…".
#[cfg(not(target_os = "android"))]
#[component]
fn App() -> Element {
    let errors = use_signal(|| 0_u64);
    let player = use_signal(|| 0_u64);
    let collection = use_signal(|| 0_u64);
    let cast = use_signal(|| 0_u64);
    let remote = use_signal(|| 0_u64);
    let route = use_signal(router::current);
    let discover = use_signal(|| 0_u64);
    let crates = use_signal(|| 0_u64);
    use_hook(move || {
        notify::install(notify::Revisions {
            errors,
            player,
            collection,
            cast,
            remote,
            route,
            discover,
            crates,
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
        Page::NotFound => rsx! {
            p { class: "state-message", "Sorry, nothing found." }
        },
    };
    rsx! {
        layout::MainLayout { {body} }
    }
}
