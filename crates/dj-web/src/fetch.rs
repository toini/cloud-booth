//! The worker's two byte sources: the stream proxy over synchronous range requests (allowed in a worker, never on
//! the page), and the prefetched `Blob` through `FileReaderSync`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use js_sys::{ArrayBuffer, Uint8Array};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Blob, FileReaderSync, XmlHttpRequest, XmlHttpRequestResponseType};

use crate::reader::Fetch;

thread_local! {
    /// The HTTP status of the last range request, 0 for no answer. The worker reads it after a failed open or decode,
    /// so `player.js` can tell an expired session (401), a dropped connection (0) and a file it cannot decode (206) apart.
    static LAST_STATUS: Cell<u16> = const { Cell::new(0) };
    /// Blobs by key: a `Blob` is a `JsValue`, which is not `Send`, and the decoder's source must be.
    static BLOBS: RefCell<HashMap<u32, Blob>> = RefCell::new(HashMap::new());
    static NEXT_BLOB: Cell<u32> = const { Cell::new(1) };
}

pub fn last_status() -> u16 {
    LAST_STATUS.with(Cell::get)
}

fn js_io(kind: io::ErrorKind, e: &JsValue) -> io::Error {
    io::Error::new(kind, format!("{e:?}"))
}

/// Range requests to the stream proxy. The session cookie goes with them: the URL carries no token.
pub struct XhrFetch {
    pub url: String,
}

impl Fetch for XhrFetch {
    fn fetch(&self, start: u64, end: u64) -> io::Result<(Vec<u8>, u64)> {
        let abort = |e: JsValue| js_io(io::ErrorKind::ConnectionAborted, &e);
        LAST_STATUS.with(|s| s.set(0));
        let xhr = XmlHttpRequest::new().map_err(abort)?;
        xhr.open_with_async("GET", &self.url, false)
            .map_err(abort)?;
        xhr.set_request_header("Range", &format!("bytes={start}-{}", end.saturating_sub(1)))
            .map_err(abort)?;
        xhr.set_response_type(XmlHttpRequestResponseType::Arraybuffer);
        // A synchronous send throws on a network failure.
        xhr.send().map_err(abort)?;
        let status = xhr.status().map_err(abort)?;
        LAST_STATUS.with(|s| s.set(status));
        if status != 200 && status != 206 {
            return Err(io::Error::other(format!("http {status}")));
        }
        let body = xhr.response().map_err(abort)?;
        let bytes = body
            .dyn_into::<ArrayBuffer>()
            .map(|b| Uint8Array::new(&b).to_vec())
            .map_err(abort)?;
        if status == 200 {
            // No range support: the whole file came.
            let total = bytes.len() as u64;
            let s = usize::try_from(start.min(total)).unwrap_or(usize::MAX);
            let e = usize::try_from(end.min(total)).unwrap_or(usize::MAX);
            return Ok((bytes[s..e].to_vec(), total));
        }
        let total = xhr
            .get_response_header("Content-Range")
            .ok()
            .flatten()
            .and_then(|h| total_of(&h))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no Content-Range"))?;
        Ok((bytes, total))
    }
}

/// The total length from a `Content-Range: bytes 0-99/1234` header.
fn total_of(header: &str) -> Option<u64> {
    header.rsplit('/').next()?.trim().parse().ok()
}

/// A prefetched file (`prefetch.js`), read in slices without the network.
pub struct BlobFetch {
    key: u32,
}

impl BlobFetch {
    pub fn new(blob: Blob) -> Self {
        let key = NEXT_BLOB.with(|n| {
            let k = n.get();
            n.set(k.wrapping_add(1));
            k
        });
        BLOBS.with(|b| b.borrow_mut().insert(key, blob));
        Self { key }
    }
}

impl Drop for BlobFetch {
    fn drop(&mut self) {
        BLOBS.with(|b| b.borrow_mut().remove(&self.key));
    }
}

impl Fetch for BlobFetch {
    fn fetch(&self, start: u64, end: u64) -> io::Result<(Vec<u8>, u64)> {
        let fail = |e: JsValue| js_io(io::ErrorKind::Other, &e);
        let blob = BLOBS
            .with(|b| b.borrow().get(&self.key).cloned())
            .ok_or_else(|| io::Error::other("blob dropped"))?;
        let total = blob.size() as u64;
        let slice = blob
            .slice_with_f64_and_f64(start as f64, end.min(total) as f64)
            .map_err(fail)?;
        let buf = FileReaderSync::new()
            .map_err(fail)?
            .read_as_array_buffer(&slice)
            .map_err(fail)?;
        Ok((Uint8Array::new(&buf).to_vec(), total))
    }
}

/// The stream until the file has been downloaded whole, then the downloaded copy: the same bytes, so the decoder
/// reads on where it is and notices nothing.
pub struct StreamThenBlob {
    stream: XhrFetch,
    local: Local,
}

/// Where [`StreamThenBlob`] looks for the downloaded copy; the worker sets it when the download completes.
#[derive(Clone, Default)]
pub struct Local(Arc<Mutex<Option<BlobFetch>>>);

impl Local {
    pub fn set(&self, blob: Blob) {
        *self.lock() = Some(BlobFetch::new(blob));
    }

    fn lock(&self) -> MutexGuard<'_, Option<BlobFetch>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl StreamThenBlob {
    pub fn new(url: String, local: Local) -> Self {
        Self {
            stream: XhrFetch { url },
            local,
        }
    }
}

impl Fetch for StreamThenBlob {
    fn fetch(&self, start: u64, end: u64) -> io::Result<(Vec<u8>, u64)> {
        let mut local = self.local.lock();
        if let Some(blob) = local.as_ref() {
            if let Ok(answer) = blob.fetch(start, end) {
                return Ok(answer);
            }
            // A copy that cannot be read: the stream still can.
            *local = None;
        }
        drop(local);
        self.stream.fetch(start, end)
    }
}

#[cfg(test)]
mod tests {
    use super::total_of;

    #[test]
    fn content_range_totals() {
        assert_eq!(total_of("bytes 0-99/1234"), Some(1234));
        assert_eq!(total_of("bytes 0-99/*"), None);
        assert_eq!(total_of("garbage"), None);
    }
}
