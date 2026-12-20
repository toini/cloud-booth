//! `AuthService`: the Google token, through `auth.js` (Google Identity Services).
//!
//! Every call degrades when `auth.js` lacks a function: a browser holding a stale
//! cached `auth.js` against a newer app used to throw during startup and strand
//! the app on "Checking authentication…". Degrading always beats bricking the shell.

use crate::browser;
use crate::js::{self, CallError};
use crate::router;
use crate::services::errors;

const TOKEN_KEY: &str = "access_token";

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

/// `authGetToken()`: the current token, no renewal.
pub async fn current_token() -> Option<String> {
    js::call_window("authGetToken", &[])
        .await
        .ok()
        .and_then(|v| js::non_empty(&v))
}

/// `authRefreshToken()`: a fresh token without a consent screen, or `None`.
pub async fn refresh_token() -> Option<String> {
    js::call_window("authRefreshToken", &[])
        .await
        .ok()
        .and_then(|v| js::non_empty(&v))
}

/// `authSyncProxyCookie()`: the proxy cookie holds the token sessionStorage has.
pub async fn sync_proxy_cookie() {
    let _ = js::call_window("authSyncProxyCookie", &[]).await;
}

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

/// The Sign out button: ends the server session too.
pub async fn log_out() {
    if js::call_window("authLogout", &[]).await.is_err() {
        sign_out().await;
    }
}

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
    sign_out().await;

    let mut query = if had_token {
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

fn describe(e: &CallError) -> String {
    match e {
        CallError::Missing => "JSException: the function is not defined in auth.js".to_owned(),
        CallError::Threw(v) => format!("JSException: {}", browser::js_error_text(v)),
    }
}
