//! `Pages/Home.razor`: the collection view is the app; "/" is just an entry point.

use dioxus::prelude::*;

use crate::router;

#[component]
pub fn Home() -> Element {
    use_hook(|| router::replace("/music"));
    rsx! {}
}
