//! `Pages/Music.razor`: the landing page, and the collection-file picker when
//! Drive holds several `collection.nml`.

use std::time::Duration;

use dioxus::prelude::*;
use tgd_core::discover::genres;

use crate::browser;
use crate::notify;
#[cfg(target_arch = "wasm32")]
use crate::router;
use crate::services::collection;

/// Longer than a first load should take; a real Drive has needed about a minute.
const SLOW_LOAD: Duration = Duration::from_secs(75);

#[component]
pub fn Music() -> Element {
    use_hook(|| browser::set_title("Collection · Cloud Booth"));
    let candidates = use_resource(|| async {
        // The sidebar already reports load failures; the picker is optional.
        collection::list_candidates().await.unwrap_or_default()
    });
    let candidates = candidates.read().clone().unwrap_or_default();
    // The sidebar's load, shared: this starts no second download. On a TV and a phone the sidebar is closed, so
    // the page says that the collection is still coming.
    let load = use_resource(|| {
        notify::watch_reload();
        async { collection::get_collection().await.is_ok() }
    });
    let loaded = *load.read();
    notify::watch_collection();
    // Retry also shows while a load runs on, when it takes this long.
    let mut slow = use_signal(|| false);
    use_resource(move || {
        notify::watch_reload();
        async move {
            slow.set(false);
            browser::sleep(SLOW_LOAD).await;
            slow.set(true);
        }
    });
    let stuck = loaded.is_none() && slow();
    let retry = move |_| collection::reload();
    let resolved = collection::resolved_file_id().unwrap_or_default();

    let on_pick = move |e: Event<FormData>| {
        let id = e.value();
        if id.is_empty() || Some(&id) == collection::resolved_file_id().as_ref() {
            return;
        }
        collection::use_file_id(&id);
        // Full reload: the sidebar tree and any open playlist are built from the
        // old collection and must be rebuilt from scratch.
        #[cfg(target_arch = "wasm32")]
        router::force_load("/music");
        // No page load on Android: the components load the picked file themselves.
        #[cfg(not(target_arch = "wasm32"))]
        collection::reload();
    };

    rsx! {
        div { class: "empty-state",
            span { class: "empty-icon", aria_hidden: "true", "♫" }
            h1 { "Your collection" }
            p { role: "status",
                match loaded {
                    None if stuck => "This is taking longer than usual.",
                    None => collection::loading_step(),
                    Some(true) => "Pick a playlist from the sidebar to see its tracks.",
                    Some(false) => "Your collection could not be loaded.",
                }
            }
            if stuck || loaded == Some(false) {
                button { class: "discover-button", onclick: crate::platform::on_ui(retry), "Retry" }
            }
            // The sidebar has these as single letters, and on a phone it is closed.
            nav { class: "discover-start", aria_label: "Discover new releases", "data-discover-start": "",
                h2 { "Discover new releases" }
                div { class: "discover-start-links",
                    for genre in genres::ALL {
                        a { key: "{genre}", class: "discover-button", href: "discover/{genre}", "{genre} · {genres::name(genre)}" }
                    }
                }
            }
            if candidates.len() > 1 {
                div { class: "collection-picker",
                    label { r#for: "collection-select", "Collection file" }
                    select { id: "collection-select", value: "{resolved}", onchange: crate::platform::on_ui(on_pick),
                        for c in candidates.iter() {
                            option { key: "{c.id}", value: "{c.id}", selected: c.id == resolved, "{c.describe()}" }
                        }
                    }
                    p { class: "hint",
                        "{candidates.len()} files named collection.nml exist in this Drive. The newest Traktor version folder is preferred, backups last."
                    }
                }
            }
        }
    }
}
