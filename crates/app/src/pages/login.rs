//! `Pages/Login.razor`.

use dioxus::prelude::*;

use crate::browser;
use crate::router;
use crate::services::auth;

#[component]
pub fn Login() -> Element {
    use_hook(|| browser::set_title("Sign in · Cloud Booth"));
    let mut busy = use_signal(|| false);
    let mut failed = use_signal(|| false);
    let expired = router::query("expired").is_some_and(|v| !v.is_empty());

    let sign_in = move |_| {
        busy.set(true);
        failed.set(false);
        spawn(async move {
            // Resolves when Google's callback fires, so no polling loop.
            let token = auth::sign_in().await;
            busy.set(false);
            if token.as_deref().is_none_or(|t| t.trim().is_empty()) {
                failed.set(true);
                return;
            }
            let return_to = router::query("returnTo").filter(|r| !r.is_empty());
            router::force_load(return_to.as_deref().unwrap_or("/music"));
        });
    };

    rsx! {
        div { class: "login-shell",
            div { class: "login-card",
                div { class: "login-brand",
                    span { class: "login-logo", "CLOUD BOOTH" }
                    span { class: "login-sub", "Google Drive" }
                }
                p { class: "login-lead", "Stream your Traktor collection straight from Drive." }
                if expired {
                    p { class: "login-notice", role: "status",
                        "Your session expired. Please sign in again."
                    }
                }
                if failed() {
                    p { class: "login-notice error", role: "alert",
                        "Sign-in was cancelled or failed. Try again."
                    }
                }
                button { class: "btn-google", onclick: crate::platform::on_ui(sign_in), disabled: busy(),
                    if busy() {
                        "Signing in…"
                    } else {
                        "Sign in with Google"
                    }
                }
                p { class: "login-scope", "Read-only access to your Drive files." }
            }
        }
    }
}
