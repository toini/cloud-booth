//! `AuthService`: the Google token, through `auth.js` (Google Identity Services).
//!
//! Every call degrades when `auth.js` lacks a function: a browser holding a stale
//! cached `auth.js` against a newer app used to throw during startup and strand
//! the app on "Checking authentication…". Degrading always beats bricking the shell.
//!
//! On Android the token comes from the media service's credential store instead (`MediaBridge.accessToken`:
//! the development token, or one refreshed from the device session, ADR 20261220-52), and signing in is
//! the Android shell's own screen.

use crate::browser;
#[cfg(target_arch = "wasm32")]
use crate::js::{self, CallError};
use crate::router;
#[cfg(target_arch = "wasm32")]
use crate::services::errors;

const TOKEN_KEY: &str = "access_token";

#[cfg(target_arch = "wasm32")]
/// The current token, or `None` if absent or expired and the server has no
/// session to renew it from (ADR 20261101-38).
pub async fn get_token() -> Option<String> {
    match js::call_window("authEnsureToken", &[]).await {
        Ok(v) => return js::non_empty(&v),
        Err(CallError::Missing | CallError::Threw(_)) => {
            // An auth.js from before authEnsureToken: the synchronous getter still works.
        }
    }
    match js::call_window("authGetToken", &[]).await {
        Ok(v) => js::non_empty(&v),
        Err(e) => {
            errors::report(
                "auth.js is out of date — reload the page (Cmd+Shift+R) if this persists",
                Some(describe(&e)),
            );
            raw_token()
        }
    }
}

/// The token sessionStorage holds right now, without asking auth.js.
#[must_use]
pub fn raw_token() -> Option<String> {
    browser::session_get(TOKEN_KEY).filter(|t| !t.trim().is_empty())
}

#[cfg(target_arch = "wasm32")]
/// `authGetToken()`: the current token, no renewal.
pub async fn current_token() -> Option<String> {
    js::call_window("authGetToken", &[])
        .await
        .ok()
        .and_then(|v| js::non_empty(&v))
}

#[cfg(target_arch = "wasm32")]
/// `authRefreshToken()`: a fresh token without a consent screen, or `None`.
pub async fn refresh_token() -> Option<String> {
    js::call_window("authRefreshToken", &[])
        .await
        .ok()
        .and_then(|v| js::non_empty(&v))
}

#[cfg(target_arch = "wasm32")]
/// `authSyncProxyCookie()`: the proxy cookie holds the token sessionStorage has.
pub async fn sync_proxy_cookie() {
    let _ = js::call_window("authSyncProxyCookie", &[]).await;
}

#[cfg(target_arch = "wasm32")]
pub async fn sign_in() -> Option<String> {
    match js::call_window("googleLogin", &[]).await {
        Ok(v) => js::non_empty(&v),
        Err(e) => {
            errors::report(
                "Could not start Google sign-in — auth.js failed to load",
                Some(describe(&e)),
            );
            None
        }
    }
}

#[cfg(target_arch = "wasm32")]
/// The Sign out button: ends the server session too.
pub async fn log_out() {
    if js::call_window("authLogout", &[]).await.is_err() {
        sign_out().await;
    }
}

#[cfg(target_arch = "wasm32")]
/// Forgets this tab's token only.
pub async fn sign_out() {
    if js::call_window("authSignOut", &[]).await.is_err() {
        browser::session_remove(TOKEN_KEY);
    }
}

/// Clears the dead token and sends the user to sign in. Only says the session
/// "expired" if there was a token: a first-time visitor gets here too.
pub async fn handle_expired(return_to: Option<&str>) {
    let had_token = raw_token().is_some();
    ask_to_sign_in(had_token, return_to).await;
}

/// To the sign-in page and then back here, when the media service found the session ended (Android). Returns whether
/// it had: `false` leaves the user where they are.
pub async fn left_signed_out() -> bool {
    if cfg!(target_arch = "wasm32") || get_token().await.is_some() {
        return false;
    }
    ask_to_sign_in(true, Some(&router::current())).await;
    true
}

async fn ask_to_sign_in(expired: bool, return_to: Option<&str>) {
    sign_out().await;

    let mut query = if expired {
        "?expired=1".to_owned()
    } else {
        String::new()
    };
    if let Some(r) = return_to.filter(|r| !r.is_empty()) {
        query.push(if query.is_empty() { '?' } else { '&' });
        query.push_str("returnTo=");
        query.push_str(&browser::escape_data(r));
    }
    router::navigate(&format!("/login{query}"));
}

#[cfg(target_arch = "wasm32")]
fn describe(e: &CallError) -> String {
    match e {
        CallError::Missing => "JSException: the function is not defined in auth.js".to_owned(),
        CallError::Threw(v) => format!("JSException: {}", browser::js_error_text(v)),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{
    current_token, get_token, log_out, refresh_token, sign_in, sign_out, sync_proxy_cookie,
};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::TOKEN_KEY;
    use crate::platform::native as platform;

    /// A token from the credential store, kept in session storage as the web keeps it, so
    /// [`super::raw_token`] works alike.
    async fn ask(force: bool) -> Option<String> {
        #[cfg(target_os = "android")]
        {
            use crate::android::bridge::{self, Token};
            match bridge::access_token(force).await {
                Token::Fresh(t) => {
                    platform::session_set(TOKEN_KEY, &t);
                    Some(t)
                }
                Token::SignedOut => {
                    platform::session_remove(TOKEN_KEY);
                    None
                }
                // The network: keep what we had, as auth.js does offline.
                Token::Failed => super::raw_token(),
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = force;
            super::raw_token()
        }
    }

    pub async fn get_token() -> Option<String> {
        ask(false).await
    }

    pub async fn current_token() -> Option<String> {
        super::raw_token()
    }

    pub async fn refresh_token() -> Option<String> {
        ask(true).await
    }

    /// No proxy cookie on Android: streams carry a cast ticket.
    pub async fn sync_proxy_cookie() {}

    /// Signing in is the Android shell's own screen (`android/mod.rs`), not a page.
    pub async fn sign_in() -> Option<String> {
        None
    }

    pub async fn log_out() {
        #[cfg(target_os = "android")]
        {
            let _ = crate::android::bridge::sign_out().await;
        }
        sign_out().await;
        crate::services::cache::clear().await;
        // Notices about that account's files.
        crate::services::errors::clear();
    }

    /// No page load clears the app's memory here, so the collection goes too: the next sign-in may be
    /// someone else's.
    pub async fn sign_out() {
        platform::session_remove(TOKEN_KEY);
        crate::services::collection::invalidate();
        crate::services::search::forget();
    }
}
