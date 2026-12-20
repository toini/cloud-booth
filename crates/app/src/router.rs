//! Client-side navigation, as Blazor's `NavigationManager` and `Router` did it:
//! every same-origin `<a href>` click is taken over and becomes a history entry,
//! and `popstate` (Back, or a script's `history.pushState` plus a `popstate`
//! event) re-renders the matching page. The app keeps running across these, so
//! playback and the player's queue survive browsing.

use dioxus::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::browser;
use crate::notify;

/// The page a path renders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Login,
    Music,
    Playlist(String),
    /// `/discover/{Genre}` and `/discover/{Genre}/{Tab}`.
    Discover {
        genre: String,
        tab: Option<String>,
    },
    /// `/discover/{Genre}/list/{CrateId}` and `…/{CrateId}/{Tab}`.
    Crate {
        genre: String,
        crate_id: String,
        tab: Option<String>,
    },
    NotFound,
}

#[must_use]
pub fn parse(path: &str) -> Page {
    let path = path.split(['?', '#']).next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    if path.is_empty() || path == "/" {
        return Page::Home;
    }
    if lower == "/login" {
        return Page::Login;
    }
    if lower == "/music" {
        return Page::Music;
    }
    if let Some(uuid) = lower
        .strip_prefix("/playlist/")
        .map(|_| &path["/playlist/".len()..])
        && !uuid.is_empty()
        && !uuid.contains('/')
    {
        return Page::Playlist(uuid.to_owned());
    }
    if lower.starts_with("/discover/") {
        let rest = path["/discover/".len()..].trim_end_matches('/');
        let parts: Vec<&str> = rest.split('/').collect();
        // Genres are letters and crate ids slugs: nothing to decode.
        let decode = |s: &str| s.to_owned();
        return match parts.as_slice() {
            [genre] if !genre.is_empty() => Page::Discover {
                genre: decode(genre),
                tab: None,
            },
            [genre, tab] if !genre.is_empty() && !tab.is_empty() => Page::Discover {
                genre: decode(genre),
                tab: Some(decode(tab)),
            },
            [genre, list, id] if list.eq_ignore_ascii_case("list") && !id.is_empty() => {
                Page::Crate {
                    genre: decode(genre),
                    crate_id: decode(id),
                    tab: None,
                }
            }
            [genre, list, id, tab] if list.eq_ignore_ascii_case("list") && !id.is_empty() => {
                Page::Crate {
                    genre: decode(genre),
                    crate_id: decode(id),
                    tab: Some(decode(tab)),
                }
            }
            _ => Page::NotFound,
        };
    }
    Page::NotFound
}

/// The current path and query, e.g. "/playlist/abc?x=1".
#[must_use]
pub fn current() -> String {
    browser::window()
        .map(|w| {
            let loc = w.location();
            format!(
                "{}{}",
                loc.pathname().unwrap_or_default(),
                loc.search().unwrap_or_default()
            )
        })
        .unwrap_or_default()
}

/// A query parameter of the current URL.
#[must_use]
pub fn query(name: &str) -> Option<String> {
    let search = browser::window()?.location().search().ok()?;
    web_sys::UrlSearchParams::new_with_str(&search)
        .ok()?
        .get(name)
}

fn set_route(url: String) {
    if let Some(mut r) = notify::revisions().map(|r| r.route)
        && let Ok(mut v) = r.try_write()
        && *v != url
    {
        *v = url;
    }
}

/// `NavigationManager.NavigateTo(url)`: a new history entry, no reload.
pub fn navigate(url: &str) {
    if let Some(h) = browser::window().and_then(|w| w.history().ok()) {
        let _ = h.push_state_with_url(&JsValue::NULL, "", Some(url));
    }
    set_route(current());
}

/// `NavigateTo(url, replace: true)`.
pub fn replace(url: &str) {
    if let Some(h) = browser::window().and_then(|w| w.history().ok()) {
        let _ = h.replace_state_with_url(&JsValue::NULL, "", Some(url));
    }
    set_route(current());
}

/// `NavigateTo(url, forceLoad: true)`: a full page load.
pub fn force_load(url: &str) {
    if let Some(w) = browser::window() {
        let _ = w.location().assign(url);
    }
}

/// Wires `popstate` and the document-wide link interception. Called once.
pub fn install() {
    let Some(window) = browser::window() else {
        return;
    };

    let on_pop = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
        set_route(current());
    });
    let _ = window.add_event_listener_with_callback("popstate", on_pop.as_ref().unchecked_ref());
    on_pop.forget();

    let on_click = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        if let Some(url) = internal_link(&e) {
            e.prevent_default();
            navigate(&url);
        }
    });
    if let Some(doc) = browser::document() {
        let _ = doc.add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
    }
    on_click.forget();
}

/// The same-origin URL a plain left click on a link goes to, if Blazor would
/// have handled it in-app: no modifier key, no `target`, no `download`.
fn internal_link(e: &web_sys::MouseEvent) -> Option<String> {
    if e.default_prevented()
        || e.button() != 0
        || e.ctrl_key()
        || e.meta_key()
        || e.shift_key()
        || e.alt_key()
    {
        return None;
    }
    let target = e.target()?.dyn_into::<web_sys::Element>().ok()?;
    let anchor = target.closest("a[href]").ok()??;
    if anchor.has_attribute("download")
        || anchor
            .get_attribute("target")
            .is_some_and(|t| !t.is_empty() && t != "_self")
    {
        return None;
    }
    let href = anchor.get_attribute("href")?;
    let base = browser::document()?.base_uri().ok()??;
    let url = web_sys::Url::new_with_base(&href, &base).ok()?;
    let origin = browser::window()?.location().origin().ok()?;
    if url.origin() != origin {
        return None;
    }
    Some(format!("{}{}{}", url.pathname(), url.search(), url.hash()))
}

/// The current route, subscribing the caller to changes.
#[must_use]
pub fn use_route() -> String {
    notify::revisions().map(|r| (r.route)()).unwrap_or_default()
}

/// Whether a link to `href` is the current page: Blazor's `NavLink` with
/// `NavLinkMatch.All` (`prefix` false) or `Prefix`.
#[must_use]
pub fn is_active(route: &str, href: &str, prefix: bool) -> bool {
    let path = route.split(['?', '#']).next().unwrap_or("");
    let href = if href.starts_with('/') {
        href.to_owned()
    } else {
        format!("/{href}")
    };
    if prefix {
        path.eq_ignore_ascii_case(&href)
            || path
                .to_ascii_lowercase()
                .starts_with(&format!("{}/", href.to_ascii_lowercase()))
    } else {
        path.eq_ignore_ascii_case(&href)
    }
}

/// `<NavLink>`: an `<a>` that carries `active` while it is the current page.
#[component]
pub fn NavLink(
    href: String,
    class: String,
    #[props(default)] title: Option<String>,
    #[props(default)] prefix: bool,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let route = use_route();
    let active = is_active(&route, &href, prefix);
    let class = if active {
        format!("{class} active")
    } else {
        class
    };
    rsx! {
        a { href: "{href}", class: "{class}", title, ..attributes, {children} }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_routes() {
        assert_eq!(parse("/"), Page::Home);
        assert_eq!(parse("/login?returnTo=%2Fmusic"), Page::Login);
        assert_eq!(parse("/Music"), Page::Music);
        assert_eq!(parse("/playlist/abc"), Page::Playlist("abc".into()));
        assert_eq!(parse("/playlist/"), Page::NotFound);
        assert_eq!(
            parse("/discover/P"),
            Page::Discover {
                genre: "P".into(),
                tab: None
            }
        );
        assert_eq!(
            parse("/discover/H/seeds#seed-x"),
            Page::Discover {
                genre: "H".into(),
                tab: Some("seeds".into())
            }
        );
        assert_eq!(
            parse("/discover/P/list/halloween-1a2b3c/tracks"),
            Page::Crate {
                genre: "P".into(),
                crate_id: "halloween-1a2b3c".into(),
                tab: Some("tracks".into())
            }
        );
        assert_eq!(parse("/nope"), Page::NotFound);
    }

    #[test]
    fn nav_link_matching() {
        assert!(is_active("/playlist/abc", "/playlist/abc", false));
        assert!(!is_active("/playlist/abcd", "/playlist/abc", false));
        assert!(is_active("/discover/P/list/1", "discover/P", true));
        assert!(!is_active("/discover/PX", "discover/P", true));
    }
}
