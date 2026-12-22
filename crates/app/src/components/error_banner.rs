//! `Components/ErrorBanner.razor`.

use dioxus::prelude::*;

use crate::notify;
use crate::services::errors::{self, Severity};

#[component]
pub fn ErrorBanner() -> Element {
    notify::watch_errors();
    let mut expanded = use_signal(|| false);
    let entries = errors::entries();
    if entries.is_empty() {
        return rsx! {};
    }
    let error_count = entries
        .iter()
        .filter(|e| e.severity == Severity::Error)
        .count();
    let any_error = error_count > 0;
    let n = entries.len();
    let title = if !any_error {
        if n == 1 {
            "Notice".to_owned()
        } else {
            format!("{n} notices")
        }
    } else if error_count == 1 {
        "1 error".to_owned()
    } else {
        format!("{error_count} errors")
    };
    let latest = entries.first().cloned();

    rsx! {
        div {
            class: if any_error { "error-banner level-error" } else { "error-banner level-info" },
            role: if any_error { "alert" } else { "status" },
            // Collapsed, the banner is a single line: the newest entry, cut to
            // fit, with the full text in its tooltip and behind "Show details".
            div { class: "error-banner-head",
                span { class: "error-banner-title", "{title}" }
                if let Some(latest) = latest.filter(|_| !expanded()) {
                    span { class: "error-banner-peek", title: "{latest.summary}",
                        span { class: "error-time", "{latest.time()}" }
                        span { class: "error-summary", "{latest.summary}" }
                    }
                }
                button {
                    class: "error-banner-toggle",
                    aria_expanded: if expanded() { "true" } else { "false" },
                    onclick: move |_| expanded.toggle(),
                    if expanded() {
                        "Hide"
                    } else {
                        "Show details"
                    }
                }
                button {
                    class: "error-banner-close",
                    aria_label: "Dismiss",
                    onclick: crate::platform::on_ui(move |_| errors::clear()),
                    "✕"
                }
            }
            if expanded() {
                ul { class: "error-list",
                    for entry in entries {
                        li { class: if entry.severity == Severity::Error { "is-error" } else { "is-info" },
                            span { class: "error-time", "{entry.time()}" }
                            span { class: "error-summary", "{entry.summary}" }
                            if let Some(detail) = entry.detail.filter(|d| !d.is_empty()) {
                                pre { class: "error-detail", "{detail}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
