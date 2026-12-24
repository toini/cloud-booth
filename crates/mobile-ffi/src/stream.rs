//! A Drive file read through the server's cast relay, as `Read + Seek` for the DJ engine's decoder (ADR 20261220-83 §5).
//! It does for the engine what `TicketDataSource` does for ExoPlayer:
//!
//! - every request is ranged, so the relay answers with the file's size in `Content-Range` and never streams a whole
//!   1-2 GB set in one response (past Cloud Run's limit);
//! - it reads [`CHUNK`]-sized slices, under the relay's 8 MiB cap per answer, and keeps the last one;
//! - when the relay refuses the ticket (`403`, or `401` with `X-Cast-Ticket: no-token`) it mints a fresh one and
//!   retries once.
//!
//! The URL carries a cast ticket: it is never logged or put in an error.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Arc;

use crate::http::{Http, HttpRequest, HttpResponse};

/// One ranged read: about 6 s of a 44.1 kHz WAV, a minute of a 320 kbps MP3.
pub(crate) const CHUNK: u64 = 2 * 1024 * 1024;

/// Mints a stream URL for the file; `fresh` skips any cached ticket. Fails with [`unreachable`] when there is no connection.
pub(crate) type Mint = Box<dyn Fn(bool) -> io::Result<String> + Send + Sync>;

/// The server did not answer at all: the connection's fault, not the file's.
pub(crate) fn unreachable(detail: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotConnected, detail)
}

pub(crate) struct TicketStream {
    http: Arc<dyn Http>,
    mint: Mint,
    url: Option<String>,
    len: Option<u64>,
    pos: u64,
    chunk_start: u64,
    chunk: Vec<u8>,
}

impl TicketStream {
    /// Opens the stream and reads its first slice, which tells the file's size.
    pub(crate) fn open(http: Arc<dyn Http>, mint: Mint) -> io::Result<Self> {
        let mut stream = Self {
            http,
            mint,
            url: None,
            len: None,
            pos: 0,
            chunk_start: 0,
            chunk: Vec::new(),
        };
        stream.fetch(0)?;
        Ok(stream)
    }

    pub(crate) fn len(&self) -> Option<u64> {
        self.len
    }

    fn fetch(&mut self, at: u64) -> io::Result<()> {
        let last = match self.len {
            Some(len) if at >= len => {
                self.chunk_start = at;
                self.chunk.clear();
                return Ok(());
            }
            Some(len) => (at + CHUNK).min(len) - 1,
            None => at + CHUNK - 1,
        };
        let mut fresh = false;
        let response = loop {
            let url = match (&self.url, fresh) {
                (Some(url), false) => url.clone(),
                _ => {
                    let url = (self.mint)(fresh)?;
                    self.url = Some(url.clone());
                    url
                }
            };
            let response = self
                .http
                .send(HttpRequest::get(url).header("range", format!("bytes={at}-{last}")))
                .map_err(unreachable)?;
            if !fresh && ticket_refused(&response) {
                fresh = true;
                continue;
            }
            break response;
        };
        match response.status {
            206 => {
                let range = response
                    .header("content-range")
                    .and_then(content_range)
                    .ok_or_else(|| io::Error::other("the stream relay sent no Content-Range"))?;
                if range.0 != at {
                    return Err(io::Error::other(format!(
                        "the stream relay answered from byte {} for byte {at}",
                        range.0
                    )));
                }
                if let Some(total) = range.1 {
                    self.len = Some(total);
                }
                self.chunk_start = at;
                self.chunk = response.body;
            }
            // The whole file: a relay or server that ignores Range.
            200 => {
                let body = response.body;
                self.len = Some(body.len() as u64);
                self.chunk_start = 0;
                self.chunk = body;
            }
            416 => {
                self.len.get_or_insert(at);
                self.chunk_start = at;
                self.chunk.clear();
            }
            status => {
                return Err(io::Error::other(format!(
                    "the stream relay answered HTTP {status}"
                )));
            }
        }
        Ok(())
    }
}

impl Read for TicketStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.len.is_some_and(|len| self.pos >= len) {
            return Ok(0);
        }
        let end = self.chunk_start + self.chunk.len() as u64;
        if self.pos < self.chunk_start || self.pos >= end {
            self.fetch(self.pos)?;
            if self.chunk.is_empty() {
                return Ok(0);
            }
        }
        let from = usize::try_from(self.pos - self.chunk_start).map_err(io::Error::other)?;
        let n = buf.len().min(self.chunk.len() - from);
        buf[..n].copy_from_slice(&self.chunk[from..from + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for TicketStream {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self
                .len
                .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "unknown length"))?
                .checked_add_signed(d),
        };
        self.pos =
            target.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before 0"))?;
        Ok(self.pos)
    }
}

/// `403`, or `401` with `X-Cast-Ticket: no-token`: the ticket expired, or the token behind it is gone.
fn ticket_refused(response: &HttpResponse) -> bool {
    match response.status {
        403 => true,
        401 => response
            .header("x-cast-ticket")
            .is_some_and(|v| v.eq_ignore_ascii_case("no-token")),
        _ => false,
    }
}

/// `bytes 0-8388607/1234567890` → `(0, Some(1234567890))`; `bytes 0-99/*` → `(0, None)`.
fn content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let start = range.split_once('-')?.0.trim().parse().ok()?;
    Some((start, total.trim().parse().ok()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A relay over `file`: honours `bytes=a-b`, caps each answer at `cap` bytes, and refuses `expired` tickets.
    pub(crate) struct Relay {
        pub(crate) file: Vec<u8>,
        cap: usize,
        pub(crate) expired: Mutex<Vec<String>>,
        refusal: (u16, Option<&'static str>),
        requests: Mutex<Vec<(String, String)>>,
    }

    /// A relay over `file` with the real 8 MiB cap.
    pub(crate) fn relay_over(file: Vec<u8>) -> Arc<Relay> {
        Arc::new(Relay {
            file,
            cap: 8 * 1024 * 1024,
            expired: Mutex::new(Vec::new()),
            refusal: (403, None),
            requests: Mutex::new(Vec::new()),
        })
    }

    impl Http for Relay {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, String> {
            let range = request
                .headers
                .iter()
                .find(|(n, _)| *n == "range")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            self.requests
                .lock()
                .unwrap()
                .push((request.url.clone(), range.clone()));
            if self.expired.lock().unwrap().contains(&request.url) {
                let mut r = HttpResponse::new(self.refusal.0, Vec::new());
                if let Some(v) = self.refusal.1 {
                    r.headers.push(("x-cast-ticket".into(), v.into()));
                }
                return Ok(r);
            }
            let spec = range.strip_prefix("bytes=").unwrap();
            let (a, b) = spec.split_once('-').unwrap();
            let a: usize = a.parse().unwrap();
            if a >= self.file.len() {
                return Ok(HttpResponse::new(416, Vec::new()));
            }
            let b: usize = b.parse::<usize>().unwrap().min(self.file.len() - 1);
            let b = b.min(a + self.cap - 1);
            let mut r = HttpResponse::new(206, self.file[a..=b].to_vec());
            r.headers.push((
                "content-range".into(),
                format!("bytes {a}-{b}/{}", self.file.len()),
            ));
            Ok(r)
        }
    }

    fn relay(len: usize, cap: usize) -> Arc<Relay> {
        Arc::new(Relay {
            file: (0..len).map(|i| (i % 251) as u8).collect(),
            cap,
            expired: Mutex::new(Vec::new()),
            refusal: (403, None),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn minting(count: Arc<AtomicUsize>) -> Mint {
        Box::new(move |fresh| {
            let n = count.fetch_add(1, Ordering::SeqCst);
            Ok(format!("https://relay/stream?ticket={n}&fresh={fresh}"))
        })
    }

    #[test]
    fn reads_the_whole_file_across_capped_answers() {
        let r = relay(5_000_000, 1_000_000);
        let mints = Arc::new(AtomicUsize::new(0));
        let mut s = TicketStream::open(r.clone(), minting(mints.clone())).unwrap();
        assert_eq!(s.len(), Some(5_000_000));
        let mut all = Vec::new();
        s.read_to_end(&mut all).unwrap();
        assert_eq!(all, r.file);
        assert_eq!(
            mints.load(Ordering::SeqCst),
            1,
            "one ticket for the whole read"
        );
        assert!(
            r.requests
                .lock()
                .unwrap()
                .iter()
                .all(|(_, range)| range.starts_with("bytes="))
        );
    }

    #[test]
    fn seeks_to_the_end_and_back_like_an_m4a_probe() {
        let r = relay(10_000_000, 8 * 1024 * 1024);
        let mut s = TicketStream::open(r.clone(), minting(Arc::new(AtomicUsize::new(0)))).unwrap();
        s.seek(SeekFrom::End(-10)).unwrap();
        let mut tail = [0u8; 10];
        s.read_exact(&mut tail).unwrap();
        assert_eq!(&tail[..], &r.file[r.file.len() - 10..]);
        s.seek(SeekFrom::Start(3)).unwrap();
        let mut head = [0u8; 4];
        s.read_exact(&mut head).unwrap();
        assert_eq!(&head[..], &r.file[3..7]);
        assert_eq!(s.read(&mut [0u8; 4]).unwrap(), 4);
        s.seek(SeekFrom::Start(10_000_000)).unwrap();
        assert_eq!(s.read(&mut [0u8; 4]).unwrap(), 0, "the end of the file");
    }

    #[test]
    fn a_refused_ticket_is_minted_again_once() {
        for refusal in [
            (403, None),
            (401, Some("no-token")),
            (401, Some("NO-TOKEN")),
        ] {
            let r = Arc::new(Relay {
                refusal,
                ..Arc::into_inner(relay(1000, 1000)).unwrap()
            });
            r.expired
                .lock()
                .unwrap()
                .push("https://relay/stream?ticket=0&fresh=false".into());
            let mints = Arc::new(AtomicUsize::new(0));
            let mut s = TicketStream::open(r.clone(), minting(mints.clone())).unwrap();
            let mut all = Vec::new();
            s.read_to_end(&mut all).unwrap();
            assert_eq!(all.len(), 1000, "{refusal:?}");
            assert_eq!(mints.load(Ordering::SeqCst), 2, "{refusal:?}");
        }
    }

    #[test]
    fn other_refusals_are_errors_not_the_end() {
        for refusal in [(401, None), (401, Some("expired")), (500, None)] {
            let r = Arc::new(Relay {
                refusal,
                ..Arc::into_inner(relay(1000, 1000)).unwrap()
            });
            r.expired
                .lock()
                .unwrap()
                .push("https://relay/stream?ticket=0&fresh=false".into());
            let err = TicketStream::open(r, minting(Arc::new(AtomicUsize::new(0))))
                .err()
                .unwrap();
            assert_ne!(err.kind(), io::ErrorKind::UnexpectedEof, "{refusal:?}");
            assert!(!err.to_string().contains("ticket="), "no URL in errors");
        }
    }

    #[test]
    fn a_second_refusal_is_an_error() {
        let r = relay(1000, 1000);
        r.expired.lock().unwrap().extend([
            "https://relay/stream?ticket=0&fresh=false".to_owned(),
            "https://relay/stream?ticket=1&fresh=true".to_owned(),
        ]);
        assert!(TicketStream::open(r, minting(Arc::new(AtomicUsize::new(0)))).is_err());
    }

    #[test]
    fn parses_content_range() {
        assert_eq!(
            content_range("bytes 0-8388607/1234567890"),
            Some((0, Some(1_234_567_890)))
        );
        assert_eq!(content_range("bytes 5-9/*"), Some((5, None)));
        assert_eq!(content_range("items 0-1/2"), None);
    }
}
