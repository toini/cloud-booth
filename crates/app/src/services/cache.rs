//! `LocalCache`: bytes for what must survive a reload: IndexedDB (`idb-cache.js`) on the web, a file per
//! key on Android. Purely an optimisation, so it never fails: a miss, or storage that is unavailable,
//! means the caller fetches from Drive as if there were no cache.

#[cfg(target_arch = "wasm32")]
pub async fn get_bytes(key: &str) -> Option<Vec<u8>> {
    use wasm_bindgen::JsCast;
    let value = crate::js::idb_get(key).await.ok()?;
    value
        .dyn_into::<js_sys::Uint8Array>()
        .ok()
        .map(|a| a.to_vec())
}

/// False when it was not stored (quota, private window, no IndexedDB).
#[cfg(target_arch = "wasm32")]
pub async fn set_bytes(key: &str, value: &[u8]) -> bool {
    let array = js_sys::Uint8Array::from(value);
    crate::js::idb_set(key, &array)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn get_bytes(key: &str) -> Option<Vec<u8>> {
    crate::platform::native::cache_get(key).await
}

#[cfg(not(target_arch = "wasm32"))]
pub async fn set_bytes(key: &str, value: &[u8]) -> bool {
    // A load that outlives a sign-out keeps nothing of that account.
    if crate::services::auth::raw_token().is_none() {
        return false;
    }
    crate::platform::native::cache_set(key, value).await
}

/// Forgets everything kept, for a sign-out: the device may be handed to someone else.
#[cfg(not(target_arch = "wasm32"))]
pub async fn clear() {
    crate::platform::native::cache_clear().await;
}
