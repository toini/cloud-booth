//! The sidebar's breakpoint and Esc key, ported from `layout.js`.

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::browser;

/// Keep in step with the max-width media queries in `css/main-layout.css`.
const NARROW: &str = "(max-width: 999.98px)";

fn media() -> Option<web_sys::MediaQueryList> {
    browser::window().and_then(|w| w.match_media(NARROW).ok().flatten())
}

/// Below the breakpoint: the sidebar is a drawer over the content.
#[must_use]
pub fn is_narrow() -> bool {
    media().is_some_and(|m| m.matches())
}

/// Calls `on_narrow` when the width crosses the breakpoint and `on_escape`
/// when Esc is pressed while the drawer is open. The listeners live as long as
/// the page.
pub fn watch(on_narrow: impl Fn(bool) + 'static, on_escape: impl Fn() + 'static) {
    if let Some(m) = media() {
        let cb = Closure::<dyn FnMut(web_sys::MediaQueryListEvent)>::new(
            move |e: web_sys::MediaQueryListEvent| on_narrow(e.matches()),
        );
        let _ = m.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
        cb.forget();
    }
    if let Some(doc) = browser::document() {
        let cb =
            Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(move |e: web_sys::KeyboardEvent| {
                let open = browser::document()
                    .and_then(|d| d.query_selector(".page.drawer-open").ok().flatten())
                    .is_some();
                if e.key() != "Escape" || !open {
                    return;
                }
                e.prevent_default();
                on_escape();
            });
        let _ = doc.add_event_listener_with_callback("keydown", cb.as_ref().unchecked_ref());
        cb.forget();
    }
}

/// Focuses the active playlist in the drawer, else the drawer itself.
pub fn focus_into(container_id: &str) {
    let Some(container) = browser::element_by_id(container_id) else {
        return;
    };
    let target = container
        .query_selector("a.tree-row.active")
        .ok()
        .flatten()
        .unwrap_or(container);
    if let Ok(el) = target.dyn_into::<web_sys::HtmlElement>() {
        let options = web_sys::FocusOptions::new();
        options.set_prevent_scroll(false);
        let _ = el.focus_with_options(&options);
    }
}
