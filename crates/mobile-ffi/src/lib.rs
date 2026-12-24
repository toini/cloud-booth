//! UniFFI bindings for the Android media service (ADR 20261220-17 §5, ADR 20261220-52): sign-in with a
//! device session, the collection read from Drive and parsed by `tgd-core`, and cast-ticket stream URLs.
//!
//! Every call blocks; Kotlin makes them off the main thread. Tokens, device sessions and ticket URLs
//! cross this boundary but are never logged, and the types holding them do not implement `Debug`.

mod api;
mod dj;
mod drive;
mod http;
mod library;
mod search;
mod stream;

use std::sync::Arc;
use std::thread;
use std::time::Instant;

use tgd_core::nml::Collection;

pub use api::{AccessGrant, DeviceSignIn, Pairing, PairingStatus, StreamTicket};
pub use dj::{DjEvent, DjItem, DjPlayer, DjTransitionKind, StreamUrls};
pub use library::{
    MediaEntry, MediaEntryKind, MediaFolder, MediaLibrary, MediaPlaylist, MediaTrack,
};
pub use search::{Found, FoundPlaylist, LibrarySearch, SpokenAnswer, SpokenSearch, decode_search};

use crate::drive::{Drive, DriveIndex, LEGACY_COLLECTION_FILE_ID};
use crate::http::{Http, ReqwestHttp};

uniffi::setup_scaffolding!();

/// The server's routes for store previews.
pub(crate) const PREVIEW_PATH: &str = "/api/proxy/discover/";

/// A path segment as the server escapes it (`Uri.EscapeDataString`): all but `A-Z a-z 0-9 - _ . ~`.
pub(crate) const URI_DATA: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum TgdError {
    /// The device session is no longer valid (revoked, expired, unreadable): sign in again.
    #[error("signed out")]
    SignedOut,
    /// The Google account is not on the server's allowlist.
    #[error("this Google account is not allowed")]
    NotAllowed,
    /// The server refused the access token: refresh it and try again.
    #[error("the access token was refused")]
    Unauthorized,
    /// Drive refused the access token: refresh it and try again.
    #[error("Drive refused the access token")]
    DriveUnauthorized,
    #[error("not found")]
    NotFound,
    #[error("network error: {detail}")]
    Network { detail: String },
    #[error("server answered HTTP {status} {code}")]
    Server { status: u16, code: String },
    #[error("{detail}")]
    Collection { detail: String },
    #[error("invalid configuration: {detail}")]
    Config { detail: String },
    /// A stream could not be opened or decoded, or the DJ engine refused a command.
    #[error("playback: {detail}")]
    Playback { detail: String },
}

/// A Kotlin callback that threw something it didn't declare.
impl From<uniffi::UnexpectedUniFFICallbackError> for TgdError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Network { detail: e.reason }
    }
}

/// A base URL without a trailing slash; http only for a local development server.
fn base_url(value: &str, what: &str) -> Result<String, TgdError> {
    let url = url::Url::parse(value.trim()).map_err(|_| TgdError::Config {
        detail: format!("{what} is not a URL"),
    })?;
    if !matches!(url.scheme(), "https" | "http") || url.host_str().is_none() {
        return Err(TgdError::Config {
            detail: format!("{what} must be an http(s) URL"),
        });
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

/// How long one step of [`TgdClient::load_library`] took, and how many things it read (files, bytes,
/// tracks). For the device's log: names no file, folder or account.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LoadStep {
    pub name: String,
    pub ms: u64,
    pub count: u64,
}

impl LoadStep {
    fn new(name: &str, since: Instant, count: usize) -> Self {
        Self {
            name: name.to_owned(),
            ms: u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX),
            count: count as u64,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct LoadedLibrary {
    pub library: MediaLibrary,
    pub search: Arc<LibrarySearch>,
    pub steps: Vec<LoadStep>,
}

fn timed<T>(
    name: &str,
    run: impl FnOnce() -> Result<T, TgdError>,
    count: impl FnOnce(&T) -> usize,
) -> Result<(T, LoadStep), TgdError> {
    let since = Instant::now();
    let value = run()?;
    let step = LoadStep::new(name, since, count(&value));
    Ok((value, step))
}

/// The best `collection.nml`: its id and bytes.
fn find_collection(drive: &Drive) -> Result<(String, Vec<u8>, Vec<LoadStep>), TgdError> {
    let (candidates, find) = timed("find", || drive.collection_candidates(), Vec::len)?;
    let best = candidates.into_iter().next().map(|c| c.file.id);
    let fallback = best.is_none();
    let id = best.unwrap_or_else(|| LEGACY_COLLECTION_FILE_ID.to_owned());
    let (bytes, download) = timed("download", || drive.download(&id), Vec::len).map_err(|e| {
        if fallback && matches!(e, TgdError::NotFound) {
            TgdError::Collection {
                detail: "No collection.nml in this Drive. Sign in with the account that holds the Traktor collection.".into(),
            }
        } else {
            e
        }
    })?;
    Ok((id, bytes, vec![find, download]))
}

/// The library as bytes, for the device to keep between starts; `None` if it cannot be written.
#[uniffi::export]
#[must_use]
pub fn encode_library(library: &MediaLibrary) -> Option<Vec<u8>> {
    library::encode(library)
}

/// What [`encode_library`] wrote; `None` when it is unreadable or from another version of the app.
#[uniffi::export]
#[must_use]
#[allow(clippy::needless_pass_by_value)] // By value is a ByteArray in Kotlin; a slice is a ByteBuffer.
pub fn decode_library(bytes: Vec<u8>) -> Option<MediaLibrary> {
    library::decode(&bytes)
}

#[derive(uniffi::Object)]
pub struct TgdClient {
    http: Arc<dyn Http>,
    server: String,
    drive: String,
}

#[uniffi::export]
impl TgdClient {
    /// `server_base_url` is our server (`https://…run.app`). `drive_api_base` replaces
    /// `https://www.googleapis.com` and is only for the debug build's fake Drive.
    #[uniffi::constructor]
    pub fn new(
        server_base_url: &str,
        drive_api_base: Option<String>,
    ) -> Result<Arc<Self>, TgdError> {
        let http = ReqwestHttp::new().map_err(|detail| TgdError::Network { detail })?;
        Self::with_http(Arc::new(http), server_base_url, drive_api_base.as_deref())
    }

    /// Completes a native sign-in (`POST /api/auth/device/code`). Two shapes:
    /// - a PKCE code: the verifier, the redirect URI and the Android client id;
    /// - an Authorization API server auth code: `code_verifier` and `redirect_uri` both `""`, and the
    ///   **web** client id the code was requested for (ADR 20261220-52, amendment 2026-12-20).
    pub fn complete_device_sign_in(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
        client_id: &str,
    ) -> Result<Arc<DeviceSignIn>, TgdError> {
        self.api()
            .device_sign_in(code, code_verifier, redirect_uri, client_id)
            .map(Arc::new)
    }

    /// Starts pairing this device from a signed-in browser (`POST /api/auth/pair/start`). `name` is
    /// what the approve page calls the device.
    pub fn start_pairing(&self, name: &str) -> Result<Arc<Pairing>, TgdError> {
        self.api().pair_start(name).map(Arc::new)
    }

    /// Whether the pairing has been approved yet (`POST /api/auth/pair/poll`).
    pub fn poll_pairing(&self, pairing: Arc<Pairing>) -> Result<PairingStatus, TgdError> {
        self.api().pair_poll(&pairing)
    }

    /// A fresh access token for a device session (`POST /api/auth/token`, `Authorization: Device`).
    pub fn refresh_access_token(
        &self,
        device_session: &str,
        force: bool,
    ) -> Result<Arc<AccessGrant>, TgdError> {
        self.api().refresh(device_session, force).map(Arc::new)
    }

    /// Revokes this device's grant only (`POST /api/auth/device/logout`).
    pub fn sign_out(&self, device_session: &str) -> Result<(), TgdError> {
        self.api().sign_out(device_session)
    }

    /// Finds `collection.nml` the way the web app does, downloads and parses it, and resolves every
    /// track to its Drive file.
    ///
    /// The three chains that need nothing from each other run at once: the audio files, the folders, and
    /// finding and downloading the collection. Each listing's own pages can only be read in order.
    pub fn load_library(&self, access_token: &str) -> Result<LoadedLibrary, TgdError> {
        let drive = Drive {
            http: self.http.as_ref(),
            base: &self.drive,
            token: access_token,
        };
        let total = Instant::now();
        let (audio, folders, found) = thread::scope(|scope| {
            let audio = scope.spawn(|| timed("audio", || drive.audio(), Vec::len));
            let folders = scope.spawn(|| timed("folders", || drive.folders(), Vec::len));
            let found = find_collection(&drive);
            (drive::join(audio), drive::join(folders), found)
        });
        let ((audio, audio_step), (folders, folders_step)) = (audio?, folders?);
        let (file_id, bytes, mut steps) = found?;
        steps.extend([audio_step, folders_step]);

        let (collection, step) = timed(
            "parse",
            || {
                Collection::parse_bytes(&bytes).map_err(|e| TgdError::Collection {
                    detail: e.to_string(),
                })
            },
            |c| c.collection_tracks().len(),
        )?;
        steps.push(step);
        let ((library, search), step) = timed(
            "build",
            || {
                let index = DriveIndex::new(audio, folders);
                let search = LibrarySearch::build(&collection, &index);
                Ok((library::build(&collection, &index, &file_id), search))
            },
            |(l, _)| l.playable_track_count as usize,
        )?;
        steps.extend([step, LoadStep::new("total", total, 0)]);
        Ok(LoadedLibrary {
            library,
            search: Arc::new(search),
            steps,
        })
    }

    /// A stream URL for one Drive file, minted with the current access token.
    pub fn mint_stream_url(
        &self,
        access_token: &str,
        file_id: &str,
        token_expires_at_ms: Option<i64>,
    ) -> Result<Arc<StreamTicket>, TgdError> {
        self.api()
            .mint(access_token, file_id, token_expires_at_ms)
            .map(Arc::new)
    }

    /// Where a store preview streams from; `path` is the server's preview route with its query.
    pub fn preview_url(&self, access_token: &str, path: &str) -> Result<String, TgdError> {
        self.api().preview_url(access_token, path)
    }
}

impl TgdClient {
    fn with_http(
        http: Arc<dyn Http>,
        server_base_url: &str,
        drive_api_base: Option<&str>,
    ) -> Result<Arc<Self>, TgdError> {
        Ok(Arc::new(Self {
            http,
            server: base_url(server_base_url, "server URL")?,
            drive: base_url(
                drive_api_base
                    .filter(|d| !d.trim().is_empty())
                    .unwrap_or(drive::DEFAULT_API_BASE),
                "Drive URL",
            )?,
        }))
    }

    fn api(&self) -> api::Api<'_> {
        api::Api {
            http: self.http.as_ref(),
            base: &self.server,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::http::{HttpRequest, HttpResponse};

    type Answer = Box<dyn Fn(&HttpRequest) -> (u16, Vec<u8>) + Send + Sync>;
    /// Method, URL, Authorization header, body.
    type Seen = (String, String, Option<String>, Option<String>);

    /// Answers from a closure and records every request.
    struct Fake {
        answer: Answer,
        seen: Mutex<Vec<Seen>>,
    }

    impl Fake {
        fn new(
            answer: impl Fn(&HttpRequest) -> (u16, Vec<u8>) + Send + Sync + 'static,
        ) -> Arc<Self> {
            Arc::new(Self {
                answer: Box::new(answer),
                seen: Mutex::new(Vec::new()),
            })
        }
    }

    impl Http for Fake {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, String> {
            let header = |n: &str| {
                request
                    .headers
                    .iter()
                    .find(|(k, _)| *k == n)
                    .map(|(_, v)| v.clone())
            };
            self.seen.lock().unwrap().push((
                request.method.to_owned(),
                request.url.clone(),
                header("authorization"),
                request
                    .body
                    .as_ref()
                    .map(|b| String::from_utf8_lossy(b).into_owned()),
            ));
            let (status, body) = (self.answer)(&request);
            Ok(HttpResponse::new(status, body))
        }
    }

    fn client(fake: &Arc<Fake>) -> Arc<TgdClient> {
        TgdClient::with_http(
            fake.clone(),
            "http://10.0.2.2:8080/",
            Some("http://10.0.2.2:5390"),
        )
        .unwrap()
    }

    fn json(v: serde_json::Value) -> (u16, Vec<u8>) {
        (200, v.to_string().into_bytes())
    }

    #[test]
    fn pairing_starts_polls_and_hands_out_a_device_session() {
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let fake = Fake::new(move |r| match r.url.as_str() {
            "http://10.0.2.2:8080/api/auth/pair/start" => json(serde_json::json!({
                "code": "BCDF-GHJK", "poll_secret": "ps", "path": "/pair?code=BCDF-GHJK",
                "expires_in": 600, "interval": 3
            })),
            "http://10.0.2.2:8080/api/auth/pair/poll" => {
                match polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
                    0 => json(serde_json::json!({ "status": "pending" })),
                    1 => json(serde_json::json!({
                        "status": "approved", "device_session": "d1.paired",
                        "access_token": "at-1", "expires_in": 3599
                    })),
                    _ => (400, br#"{"error":"expired"}"#.to_vec()),
                }
            }
            _ => (404, vec![]),
        });
        let c = client(&fake);
        let pairing = c.start_pairing("Bravia").unwrap();
        assert_eq!(pairing.code(), "BCDF-GHJK");
        assert_eq!(pairing.url(), "http://10.0.2.2:8080/pair?code=BCDF-GHJK");
        let rows = pairing.qr_rows();
        assert!(rows.len() >= 21 && rows.iter().all(|r| r.len() == rows.len()));
        assert!(matches!(
            c.poll_pairing(pairing.clone()).unwrap(),
            PairingStatus::Pending
        ));
        match c.poll_pairing(pairing.clone()).unwrap() {
            PairingStatus::Approved { sign_in } => assert_eq!(sign_in.device_session, "d1.paired"),
            _ => panic!("not approved"),
        }
        assert!(matches!(
            c.poll_pairing(pairing).unwrap(),
            PairingStatus::Expired
        ));
        let seen = fake.seen.lock().unwrap();
        assert!(seen[0].3.as_deref().unwrap().contains("Bravia"));
        assert!(
            seen[1]
                .3
                .as_deref()
                .unwrap()
                .contains("\"poll_secret\":\"ps\"")
        );
    }

    #[test]
    fn base_urls_are_checked() {
        let fake = Fake::new(|_| (200, vec![]));
        assert!(TgdClient::with_http(fake.clone(), "ftp://x", None).is_err());
        assert!(TgdClient::with_http(fake.clone(), "not a url", None).is_err());
        let c = TgdClient::with_http(fake, "https://tgd.example/", None).unwrap();
        assert_eq!(c.server, "https://tgd.example");
        assert_eq!(c.drive, "https://www.googleapis.com");
    }

    #[test]
    fn device_sign_in_and_refresh() {
        let fake = Fake::new(|r| match r.url.as_str() {
            "http://10.0.2.2:8080/api/auth/device/code" => json(serde_json::json!({
                "device_session": "d1.sealed", "access_token": "at-1", "expires_in": 3599
            })),
            "http://10.0.2.2:8080/api/auth/token" => json(serde_json::json!({
                "device_session": "d1.resealed", "access_token": "at-2", "expires_in": 3600
            })),
            _ => (404, vec![]),
        });
        let c = client(&fake);
        let signed = c
            .complete_device_sign_in(
                "code-toni",
                &"v".repeat(43),
                "dev.tgd:/oauth2redirect",
                "android.apps",
            )
            .unwrap();
        assert_eq!(signed.device_session, "d1.sealed");
        assert_eq!(signed.expires_in_seconds, 3599);
        let grant = c.refresh_access_token("d1.sealed", false).unwrap();
        assert_eq!(grant.access_token, "at-2");
        assert_eq!(grant.device_session.as_deref(), Some("d1.resealed"));
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[1].2.as_deref(), Some("Device d1.sealed"));
        assert!(seen[0].3.as_deref().unwrap().contains("\"code_verifier\""));
    }

    #[test]
    fn a_server_auth_code_is_sent_with_an_empty_verifier_and_redirect() {
        let fake = Fake::new(|_| {
            json(serde_json::json!({
                "device_session": "d1.sealed", "access_token": "at-1", "expires_in": 3599
            }))
        });
        let c = client(&fake);
        let signed = c
            .complete_device_sign_in("4/server-auth-code", "", "", "web.apps")
            .unwrap();
        assert_eq!(signed.device_session, "d1.sealed");
        let seen = fake.seen.lock().unwrap();
        let body: serde_json::Value = serde_json::from_str(seen[0].3.as_deref().unwrap()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({
                "code": "4/server-auth-code", "code_verifier": "", "redirect_uri": "", "client_id": "web.apps"
            })
        );
    }

    #[test]
    fn server_errors_map_to_what_the_app_does_next() {
        let fake = Fake::new(|r| {
            if r.url.ends_with("/api/auth/token") {
                (401, br#"{"error":"invalid_grant"}"#.to_vec())
            } else {
                (403, br#"{"error":"not_allowed"}"#.to_vec())
            }
        });
        let c = client(&fake);
        assert!(matches!(
            c.refresh_access_token("d1.x", false),
            Err(TgdError::SignedOut)
        ));
        assert!(matches!(
            c.complete_device_sign_in("c", &"v".repeat(43), "r", "id"),
            Err(TgdError::NotAllowed)
        ));
        assert!(matches!(
            c.mint_stream_url("t", "f", None),
            Err(TgdError::Unauthorized)
        ));
    }

    #[test]
    fn mint_builds_the_cast_url_and_sends_no_origin() {
        let fake = Fake::new(|r| {
            assert!(!r.headers.iter().any(|(k, _)| *k == "origin"));
            json(serde_json::json!({ "ticket": "abc.d+f", "renewKey": "k", "expiresAt": 42 }))
        });
        let t = client(&fake)
            .mint_stream_url("at-1", "drive-gig-one", Some(1000))
            .unwrap();
        assert_eq!(
            t.url,
            "http://10.0.2.2:8080/api/proxy/cast/drive-gig-one?ticket=abc.d%2Bf"
        );
        assert_eq!(t.expires_at_ms, 42);
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen[0].2.as_deref(), Some("Bearer at-1"));
        assert!(
            seen[0]
                .3
                .as_deref()
                .unwrap()
                .contains("\"tokenExpiresAt\":1000")
        );
    }

    #[test]
    fn a_preview_streams_from_the_address_the_server_names() {
        let fake = Fake::new(|r| {
            if r.url.contains("/bandcamp/1?") {
                json(serde_json::json!({ "url": "https://cdn.example/stream?sig=x" }))
            } else {
                (401, vec![])
            }
        });
        let c = client(&fake);
        let path = "/api/proxy/discover/bandcamp/1?release=https%3A%2F%2Fa.bandcamp.com";
        assert_eq!(
            c.preview_url("at-1", path).unwrap(),
            "https://cdn.example/stream?sig=x"
        );
        assert!(matches!(
            c.preview_url("old", "/api/proxy/discover/bandcamp/2?release=x"),
            Err(TgdError::Unauthorized)
        ));
        // The token goes to the server's own preview routes and nowhere else.
        assert!(c.preview_url("at-1", "@evil.example/").is_err());
        let seen = fake.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].1, format!("http://10.0.2.2:8080{path}"));
        assert_eq!(seen[0].2.as_deref(), Some("Bearer at-1"));
    }

    #[test]
    fn load_library_finds_ranks_downloads_and_resolves() {
        let fake = Fake::new(|r| {
            let url = url::Url::parse(&r.url).unwrap();
            let q = url
                .query_pairs()
                .find(|(k, _)| k == "q")
                .map(|(_, v)| v.into_owned())
                .unwrap_or_default();
            match url.path() {
                "/drive/v3/files" if q.starts_with("name = 'collection.nml'") => {
                    json(serde_json::json!({
                        "files": [
                            { "id": "nml-backup", "name": "collection.nml", "parents": ["folder-bk"], "modifiedTime": "2026-08-15T10:00:00.000Z" },
                            { "id": "nml-v441", "name": "collection.nml", "parents": ["folder-tk-441"], "modifiedTime": "2026-07-27T10:00:00.000Z" }
                        ]
                    }))
                }
                "/drive/v3/files" if q.contains("audio/") => json(serde_json::json!({
                    "files": [
                        { "id": "drive-gig-one", "name": "gig-one.mp3", "mimeType": "audio/mpeg", "parents": ["folder-gig"] },
                        { "id": "drive-z11-3", "name": "Z11-3 2021-09-17.mp3", "mimeType": "audio/mpeg", "parents": ["folder-sets"] }
                    ]
                })),
                "/drive/v3/files" => json(serde_json::json!({
                    "files": [ { "id": "folder-tk-441", "name": "Traktor 4.4.1" } ],
                    "nextPageToken": if url.query().unwrap_or("").contains("pageToken") { serde_json::Value::Null } else { "p2".into() }
                })),
                "/drive/v3/files/folder-bk" => json(serde_json::json!({ "name": "Backup" })),
                "/drive/v3/files/folder-tk-441" => {
                    json(serde_json::json!({ "name": "Traktor 4.4.1" }))
                }
                "/drive/v3/files/nml-v441" => (200, library::tests::FIXTURE.as_bytes().to_vec()),
                _ => (404, vec![]),
            }
        });
        let loaded = client(&fake).load_library("at-1").unwrap();
        let names: Vec<&str> = loaded.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "find", "download", "audio", "folders", "parse", "build", "total"
            ]
        );
        let lib = loaded.library;
        assert_eq!(
            library::decode(&library::encode(&lib).unwrap()).as_ref(),
            Some(&lib)
        );
        assert_eq!(library::decode(br#"{"v":0}"#), None);
        assert_eq!(lib.collection_file_id, "nml-v441");
        assert_eq!(lib.sets.len(), 1);
        assert_eq!(lib.sets[0].file_id, "drive-z11-3");
        let seen = fake.seen.lock().unwrap();
        assert!(seen.iter().all(|s| s.2.as_deref() == Some("Bearer at-1")));
        assert!(
            seen.iter().all(|s| !s.1.contains("at-1")),
            "never a token in a URL"
        );
        // Every part of the folder list was paged.
        assert_eq!(
            seen.iter()
                .filter(|s| s.1.contains("google-apps.folder"))
                .count(),
            2 * tgd_core::drive_query::split_by_date("").len()
        );
    }

    #[test]
    fn drive_refusing_the_token_is_its_own_error() {
        let fake = Fake::new(|_| (401, vec![]));
        assert!(matches!(
            client(&fake).load_library("old"),
            Err(TgdError::DriveUnauthorized)
        ));
    }
}
