//! `Pages/Music.razor`: the landing page, and the collection-file picker when
//! Drive holds several `collection.nml`.

use dioxus::prelude::*;

use crate::browser;
use crate::router;
use crate::services::collection;

#[component]
pub fn Music() -> Element {
    use_hook(|| browser::set_title("Collection · Traktor"));
    let candidates = use_resource(|| async {
        // The sidebar already reports load failures; the picker is optional.
        collection::list_candidates().await.unwrap_or_default()
    });
    let candidates = candidates.read().clone().unwrap_or_default();
    let resolved = collection::resolved_file_id().unwrap_or_default();

    let on_pick = move |e: Event<FormData>| {
        let id = e.value();
        if id.is_empty() || Some(&id) == collection::resolved_file_id().as_ref() {
            return;
        }
        collection::use_file_id(&id);
        // Full reload: the sidebar tree and any open playlist are built from the
        // old collection and must be rebuilt from scratch.
        router::force_load("/music");
    };

    rsx! {
        div { class: "empty-state",
            span { class: "empty-icon", aria_hidden: "true", "♫" }
            h1 { "Your collection" }
            p { "Pick a playlist from the sidebar to see its tracks." }
            if candidates.len() > 1 {
                div { class: "collection-picker",
                    label { r#for: "collection-select", "Collection file" }
                    select { id: "collection-select", value: "{resolved}", onchange: on_pick,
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
