//! Client-side navigation, as Blazor's `NavigationManager` and `Router` did it:
//! every same-origin `<a href>` click is taken over and becomes a history entry,
//! and `popstate` (Back, or a script's `history.pushState` plus a `popstate`
//! event) re-renders the matching page. The app keeps running across these, so
//! playback and the player's queue survive browsing.
//!
//! On Android there is no location bar: the history is a stack in memory (`platform::native`), the
//! WebView's link clicks are taken over by a script, and Android's Back pops the stack.

use dioxus::prelude::*;

use crate::notify;

#[cfg(target_arch = "wasm32")]
pub use web::{current, current_route, force_load, install, navigate, query, replace};

#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
pub use native::{
    back, current, current as current_route, force_load, install, navigate, query, replace,
};

/// The page a path renders.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Home,
    Login,
    Music,
    /// `/search`. What is searched for is not in the URL (services/search.rs).
    Search,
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
    /// `/spotify`: the connection.
    Spotify,
    /// `/spotify/liked` and `/spotify/playlist#{Id}`: `liked`, or the playlist's id. The id is in the fragment
    /// because browsers send that to nobody, so it is in no request log (ADR 20261222-46 §5).
    SpotifyList(String),
    NotFound,
}

#[must_use]
pub fn parse(path: &str) -> Page {
    let fragment = path.split_once('#').map_or("", |(_, f)| f);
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
    if lower == "/spotify" {
        return Page::Spotify;
    }
    if lower == "/spotify/liked" {
        return Page::SpotifyList("liked".to_owned());
    }
    if lower == "/spotify/playlist" {
        return if tgd_core::spotify::is_id(fragment) {
            Page::SpotifyList(fragment.to_owned())
        } else {
            Page::Spotify
        };
    }
    if lower == "/search" {
        return Page::Search;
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

pub(crate) fn set_route(url: String) {
    if let Some(mut r) = notify::revisions().map(|r| r.route)
        && let Ok(mut v) = r.try_write()
        && *v != url
    {
        *v = url;
    }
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
    // A link with a fragment names one page of several on the same path.
    if href.contains('#') {
        return route == href;
    }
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

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;

    use super::set_route;
    use crate::browser;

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

    /// [`current`] with the fragment: what the route signal holds.
    #[must_use]
    pub fn current_route() -> String {
        let hash = browser::window().and_then(|w| w.location().hash().ok());
        current() + &hash.unwrap_or_default()
    }

    /// A query parameter of the current URL.
    #[must_use]
    pub fn query(name: &str) -> Option<String> {
        let search = browser::window()?.location().search().ok()?;
        web_sys::UrlSearchParams::new_with_str(&search)
            .ok()?
            .get(name)
    }

    /// `NavigationManager.NavigateTo(url)`: a new history entry, no reload.
    pub fn navigate(url: &str) {
        if let Some(h) = browser::window().and_then(|w| w.history().ok()) {
            let _ = h.push_state_with_url(&JsValue::NULL, "", Some(url));
        }
        set_route(current_route());
    }

    /// `NavigateTo(url, replace: true)`.
    pub fn replace(url: &str) {
        if let Some(h) = browser::window().and_then(|w| w.history().ok()) {
            let _ = h.replace_state_with_url(&JsValue::NULL, "", Some(url));
        }
        set_route(current_route());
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
            set_route(current_route());
        });
        let _ =
            window.add_event_listener_with_callback("popstate", on_pop.as_ref().unchecked_ref());
        on_pop.forget();

        let on_click =
            Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
                if let Some(url) = internal_link(&e) {
                    e.prevent_default();
                    navigate(&url);
                }
            });
        if let Some(doc) = browser::document() {
            let _ =
                doc.add_event_listener_with_callback("click", on_click.as_ref().unchecked_ref());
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
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use dioxus::prelude::*;

    use super::set_route;
    use crate::platform::native as platform;

    #[must_use]
    pub fn current() -> String {
        platform::nav_current()
    }

    #[must_use]
    pub fn query(name: &str) -> Option<String> {
        let current = current();
        let search = current.split_once('?')?.1;
        let search = search.split('#').next().unwrap_or("");
        search.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(k) == name).then(|| decode(v))
        })
    }

    /// `application/x-www-form-urlencoded` decoding, as `URLSearchParams` does it.
    fn decode(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => out.push(b' '),
                b'%' if i + 2 < bytes.len() => {
                    match std::str::from_utf8(&bytes[i + 1..i + 3])
                        .ok()
                        .and_then(|h| u8::from_str_radix(h, 16).ok())
                    {
                        Some(b) => {
                            out.push(b);
                            i += 2;
                        }
                        None => out.push(b'%'),
                    }
                }
                b => out.push(b),
            }
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub fn navigate(url: &str) {
        platform::nav_push(url);
        set_route(current());
    }

    pub fn replace(url: &str) {
        platform::nav_replace(url);
        set_route(current());
    }

    /// No page loads on Android: the app's state is reset by the caller (sign-out), so this navigates.
    pub fn force_load(url: &str) {
        replace(url);
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))] // Android calls it (android/mod.rs)
    /// Back: one entry up. False at the first entry, where Back leaves the app.
    pub fn back() -> bool {
        let moved = platform::nav_back();
        if moved {
            set_route(current());
        }
        moved
    }

    /// Takes over the WebView's same-page link clicks: without this a link would load a page the app
    /// does not serve. Called once.
    pub fn install() {
        crate::platform::spawn(async {
            let mut channel = document::eval(CLICKS);
            while let Ok(url) = channel.recv::<String>().await {
                navigate(&url);
            }
        });
    }

    /// The web's `internal_link`, in the page: a plain left click on a same-origin link without `target`
    /// or `download`. dioxus-desktop's interpreter would otherwise cancel every link click itself and
    /// hand the URL to the system browser, so its own interception is switched off first.
    const CLICKS: &str = r#"
        if (window.interpreter) window.interpreter.intercept_link_redirects = false;
        document.addEventListener("click", (e) => {
            if (e.defaultPrevented || e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
            const a = e.target instanceof Element ? e.target.closest("a[href]") : null;
            if (!a || a.hasAttribute("download")) return;
            const target = a.getAttribute("target");
            if (target && target !== "_self") return;
            const url = new URL(a.getAttribute("href"), document.baseURI);
            if (url.origin !== location.origin) return;
            e.preventDefault();
            dioxus.send(url.pathname + url.search + url.hash);
        }, false);
        await new Promise(() => {});
    "#;

    #[cfg(test)]
    mod tests {
        use super::decode;

        #[test]
        fn decodes_query_values() {
            assert_eq!(decode("%2Fmusic"), "/music");
            assert_eq!(decode("a+b%20c"), "a b c");
            assert_eq!(decode("100%"), "100%");
        }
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
        assert_eq!(parse("/search"), Page::Search);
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
        assert_eq!(parse("/spotify?x=1"), Page::Spotify);
        assert_eq!(
            parse("/spotify/liked"),
            Page::SpotifyList("liked".to_owned())
        );
        assert_eq!(
            parse("/spotify/playlist#aBc1"),
            Page::SpotifyList("aBc1".to_owned())
        );
        assert_eq!(parse("/spotify/playlist#a/b"), Page::Spotify);
        assert_eq!(parse("/spotify/playlist"), Page::Spotify);
        assert_eq!(parse("/spotify/playlist/aBc1"), Page::NotFound);
        assert!(is_active(
            "/spotify/playlist#a",
            "/spotify/playlist#a",
            false
        ));
        assert!(!is_active(
            "/spotify/playlist#a",
            "/spotify/playlist#b",
            false
        ));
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
