//! `LocalCache`: bytes in IndexedDB (`idb-cache.js`) for what must survive a
//! reload. Purely an optimisation, so it never fails: a miss, or storage that is
//! unavailable, means the caller fetches from Drive as if there were no cache.

use wasm_bindgen::JsCast;

use crate::js;

pub async fn get_bytes(key: &str) -> Option<Vec<u8>> {
    let value = js::idb_get(key).await.ok()?;
    value
        .dyn_into::<js_sys::Uint8Array>()
        .ok()
        .map(|a| a.to_vec())
}

/// False when it was not stored (quota, private window, no IndexedDB).
pub async fn set_bytes(key: &str, value: &[u8]) -> bool {
    let array = js_sys::Uint8Array::from(value);
    js::idb_set(key, &array)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}
