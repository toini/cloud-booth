//! `Components/FolderTree.razor`: the sidebar's folders and playlists.

use std::collections::BTreeMap;
use std::rc::Rc;

use dioxus::prelude::*;
use tgd_core::models::track_date;
use tgd_core::nml::{COLLECTION_FILE_NAME, Folder, Playlist};

use crate::browser;
use crate::notify;
use crate::router::{self, NavLink};
use crate::services::drive::DriveError;
use crate::services::{auth, collection, errors};

/// Remembered per folder name (Traktor folders carry no UUID). Only folders in
/// this map deviate from the default; the rest follow `folders.len() <= 3`.
const OPEN_STATE_KEY: &str = "sidebar-folders:v1";

#[derive(Clone, PartialEq)]
enum Load {
    Loading,
    Failed(String),
    Loaded {
        folders: Vec<Folder>,
        root: Vec<Playlist>,
    },
}

fn read_open_state() -> BTreeMap<String, bool> {
    // Unreadable or old format: start from defaults.
    browser::local_get(OPEN_STATE_KEY)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn is_open(state: &BTreeMap<String, bool>, folders: &[Folder], folder: &Folder) -> bool {
    state
        .get(folder.name.as_deref().unwrap_or(""))
        .copied()
        .unwrap_or(folders.len() <= 3)
}

/// Opens the folder holding the playlist in the URL, so a reload never hides it.
fn expand_active_folder(
    route: &str,
    folders: &[Folder],
    state: &mut BTreeMap<String, bool>,
) -> bool {
    let path = route.split(['?', '#']).next().unwrap_or("");
    const PREFIX: &str = "/playlist/";
    if path.len() < PREFIX.len() || !path[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) {
        return false;
    }
    let uuid = &path[PREFIX.len()..];
    let Some(folder) = folders
        .iter()
        .find(|f| f.playlists.iter().any(|p| p.uuid == uuid))
    else {
        return false;
    };
    if is_open(state, folders, folder) {
        return false;
    }
    state.insert(folder.name.clone().unwrap_or_default(), true);
    true
}

#[component]
pub fn FolderTree() -> Element {
    let mut load = use_signal(|| Load::Loading);
    let mut open_state = use_signal(BTreeMap::<String, bool>::new);

    use_effect(move || {
        let round = notify::watch_reload();
        load.set(Load::Loading);
        spawn(async move {
            let result = collection::get_collection().await;
            if round != notify::reload_count() {
                return; // a newer load answers for this one
            }
            match result {
                Ok(c) => {
                    let folders: Vec<Folder> = c.sidebar_folders().cloned().collect();
                    let root: Vec<Playlist> = c.root_playlists().cloned().collect();
                    let mut state = read_open_state();
                    expand_active_folder(&router::current(), &folders, &mut state);
                    open_state.set(state);
                    load.set(Load::Loaded { folders, root });
                }
                Err(e @ DriveError::Auth(_)) => {
                    errors::report("Google rejected the access token", Some(e.describe()));
                    auth::handle_expired(None).await;
                }
                Err(e) => {
                    // Show the real reason: a 404 body fed to the parser used to blank the page.
                    errors::report(
                        &format!("Could not load {COLLECTION_FILE_NAME}"),
                        Some(e.describe()),
                    );
                    load.set(Load::Failed(e.to_string()));
                }
            }
        });
    });

    // A playlist opened from elsewhere opens its folder.
    let route = router::use_route();
    use_effect(use_reactive!(|route| {
        if let Load::Loaded { folders, .. } = &*load.peek() {
            let mut state = open_state.peek().clone();
            if expand_active_folder(&route, folders, &mut state) {
                open_state.set(state);
            }
        }
    }));

    let current = load.read().clone();
    let (folders, root) = match current {
        Load::Loading => {
            return rsx! {
                nav { class: "folder-tree",
                    p { class: "folder-tree-message", "Loading collection…" }
                }
            };
        }
        Load::Failed(message) => {
            return rsx! {
                nav { class: "folder-tree",
                    p { class: "folder-tree-message error", "{message}" }
                }
            };
        }
        Load::Loaded { folders, root } => (folders, root),
    };

    let state = open_state.read().clone();
    let synced = collection::last_synced_at()
        .map(|s| browser::local_date_time(s.0.timestamp_millis() as f64));
    let added = collection::last_added();

    // The toggle event carries no state, and it also fires when the app itself
    // sets the attribute, so read the element rather than flipping a bool.
    let folders_for_toggle = folders.clone();
    let apply = Rc::new(move |name: String, open: bool| {
        let mut state = open_state.peek().clone();
        let Some(folder) = folders_for_toggle
            .iter()
            .find(|f| f.name.as_deref().unwrap_or("") == name)
        else {
            return;
        };
        // Matching what was rendered means the app set it, not the user.
        if open == is_open(&state, &folders_for_toggle, folder) {
            return;
        }
        state.insert(name, open);
        if let Ok(json) = serde_json::to_string(&state) {
            browser::local_set(OPEN_STATE_KEY, &json);
        }
        let mut open_state = open_state;
        open_state.set(state);
    });
    let on_toggled = move |name: String| {
        #[cfg(target_arch = "wasm32")]
        {
            let Ok(open) = crate::js::remember_folder_open(&name) else {
                return; // module unavailable: the sidebar still works, it just forgets
            };
            let Some(open) = open.as_bool() else { return };
            apply(name, open);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            // The page is in the WebView: ask it, as remember.js's folderOpen does.
            let apply = Rc::clone(&apply);
            spawn(async move {
                let selector = serde_json::to_string(&format!(
                    "details[data-folder=\"{}\"]",
                    name.replace('\\', "\\\\").replace('"', "\\\"")
                ))
                .unwrap_or_default();
                let open = document::eval(&format!(
                    "const el = document.querySelector({selector}); return el ? el.open : null;"
                ))
                .await
                .ok()
                .and_then(|v| v.as_bool());
                if let Some(open) = open {
                    apply(name, open);
                }
            });
        }
    };

    rsx! {
        nav { class: "folder-tree",
            // One list: folders first, loose playlists after, no divider.
            for folder in folders.iter() {
                {
                    let name = folder.name.clone().unwrap_or_default();
                    let open = is_open(&state, &folders, folder);
                    let toggled = name.clone();
                    let on_toggled = on_toggled.clone();
                    rsx! {
                        details {
                            key: "{name}",
                            class: "tree-folder",
                            open,
                            "data-folder": "{name}",
                            ontoggle: crate::platform::on_ui(move |_| on_toggled(toggled.clone())),
                            summary { class: "tree-row", title: "{name}",
                                span { class: "tree-icon folder-icon", aria_hidden: "true",
                                    svg { class: "folder-closed", view_box: "0 0 16 16",
                                        path { d: "M1.5 3.5A1 1 0 0 1 2.5 2.5h3.6l1.5 1.5h5.9a1 1 0 0 1 1 1v7.5a1 1 0 0 1-1 1h-11a1 1 0 0 1-1-1z" }
                                    }
                                    svg { class: "folder-open", view_box: "0 0 16 16",
                                        path { d: "M1.5 3.5a1 1 0 0 1 1-1h3.6l1.5 1.5h5a1 1 0 0 1 1 1V6H4.3a1 1 0 0 0-.95.68L1.5 12.2z" }
                                        path { d: "M3.6 7h11.2a.6.6 0 0 1 .57.79l-1.6 4.8a1 1 0 0 1-.95.68H2.2a.4.4 0 0 1-.38-.53z" }
                                    }
                                }
                                span { class: "tree-label", "{name}" }
                                span { class: "tree-chevron", aria_hidden: "true" }
                            }
                            div { class: "folder-children",
                                for playlist in folder.playlists.iter() {
                                    PlaylistLink { key: "{playlist.uuid}", uuid: playlist.uuid.clone(), name: playlist.name.clone() }
                                }
                            }
                        }
                    }
                }
            }
            for playlist in root.iter() {
                PlaylistLink { key: "{playlist.uuid}", uuid: playlist.uuid.clone(), name: playlist.name.clone() }
            }
            if folders.is_empty() && root.is_empty() {
                p { class: "folder-tree-message", "No playlists found." }
            }
            div { class: "collection-status",
                if let Some(synced) = synced {
                    div { title: "When Drive last received a new collection.nml", "Synced {synced}" }
                }
                if let Some(added) = added {
                    {
                        let title = added
                            .title
                            .clone()
                            .unwrap_or_else(|| browser::file_name(&added.path).to_owned());
                        let date = track_date::format(added.import_date.as_deref());
                        rsx! {
                            div { class: "collection-status-added", title: "{title}", "Newest: {date} · {title}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn PlaylistLink(uuid: String, name: String) -> Element {
    rsx! {
        NavLink {
            class: "tree-row",
            href: format!("/playlist/{uuid}"),
            title: name.clone(),
            span { class: "tree-icon", aria_hidden: "true", "♫" }
            span { class: "tree-label", "{name}" }
        }
    }
}
