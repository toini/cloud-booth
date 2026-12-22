//! `DriveService` and its file index (`DriveService.Index.cs`): Drive file
//! lookups for the collection and its tracks.
//!
//! Every audio file and folder in Drive, by name, is held in memory and kept in
//! IndexedDB between visits, so switching playlists makes no Drive call at all.
//! It is built once with a paged files.list, in parts by date; afterwards each load asks Drive's
//! change feed what happened since the stored page token. The stored index is
//! rebuilt when it belongs to another account, is older than a week, or its
//! format changes. While it is being built, or without it, names are looked up
//! 40 per files.list.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Duration;

use futures::future::{Either, LocalBoxFuture, Shared};
use futures::{FutureExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tgd_core::drive_query::{is_rate_limit, split_by_date};
use tgd_core::models::FileEntry;
use tgd_core::nml::Track;
use tgd_core::time::DateTimeOffset;
use unicode_normalization::UnicodeNormalization;

use crate::browser::{self, Stopwatch, perf};
use crate::http;
use crate::services::cache;

const NAMES_PER_QUERY: usize = 40;
/// Name queries, folder lookups or parts of a listing in flight together.
const AT_ONCE: usize = 6;
/// How long opening a playlist waits for the index before it asks Drive for that playlist's files. A stored index is
/// there within this; building one takes up to a minute on a large Drive.
const INDEX_GRACE: Duration = Duration::from_millis(600);
/// Pauses before asking again when Drive asks for a slower pace.
const RATE_LIMIT_PAUSES: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(3),
];
const INDEX_KEY: &str = "drive-index:v1";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const INDEX_MAX_AGE_SECONDS: i64 = 7 * 24 * 3600;
const API: &str = "https://www.googleapis.com/drive/v3";

/// A Drive call that failed. The names are the .NET exception types, which the
/// error banner's detail line shows.
#[derive(Clone, Debug, thiserror::Error)]
pub enum DriveError {
    /// 401/403: the token is dead; searching elsewhere cannot fix it.
    #[error("{0}")]
    Auth(String),
    /// Any other non-success answer.
    #[error("{0}")]
    Request(String),
    /// No answer at all.
    #[error("{0}")]
    Network(String),
}

impl DriveError {
    /// "DriveRequestException: …", as `AppErrors.Describe` printed it.
    #[must_use]
    pub fn describe(&self) -> String {
        let kind = match self {
            Self::Auth(_) => "DriveAuthException",
            Self::Request(_) => "DriveRequestException",
            Self::Network(_) => "HttpRequestException",
        };
        format!("{kind}: {self}")
    }
}

#[derive(Clone, Debug)]
struct DriveFile {
    id: String,
    name: String,
    mime_type: String,
    parents: Vec<String>,
}

/// One candidate `collection.nml`, annotated with where it sits.
#[derive(Clone, Debug, PartialEq)]
pub struct NamedFile {
    pub id: String,
    pub name: String,
    pub modified_time: Option<DateTimeOffset>,
    pub folder_name: Option<String>,
    pub traktor_version: Option<(u32, u32, u32)>,
    pub is_backup: bool,
}

impl NamedFile {
    #[must_use]
    pub fn describe(&self) -> String {
        let mut s = format!(
            "{}/{}",
            self.folder_name
                .as_deref()
                .unwrap_or("(folder lookup failed)"),
            self.name
        );
        if let Some((a, b, c)) = self.traktor_version {
            s.push_str(&format!("  [Traktor {}]", format_version(a, b, c)));
        }
        if self.is_backup {
            s.push_str("  [backup]");
        }
        s.push_str("  modified ");
        if let Some(m) = self.modified_time {
            s.push_str(&m.date().format("%Y-%m-%d").to_string());
        }
        s
    }
}

/// .NET's `Version.ToString()` of `new Version(a, b, c)`: "4.4.1", "3.0.0".
fn format_version(a: u32, b: u32, c: u32) -> String {
    format!("{a}.{b}.{c}")
}

#[derive(Clone, Debug)]
pub struct FileMeta {
    pub modified_time: Option<DateTimeOffset>,
}

static TRAKTOR_FOLDER: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"(?i)traktor\D*(\d+)(?:\.(\d+))?(?:\.(\d+))?").ok());

fn parse_traktor_version(folder: Option<&str>) -> Option<(u32, u32, u32)> {
    let caps = TRAKTOR_FOLDER.as_ref()?.captures(folder?)?;
    let n = |i: usize| {
        caps.get(i)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0)
    };
    Some((caps.get(1)?.as_str().parse().ok()?, n(2), n(3)))
}

fn looks_like_backup(folder: Option<&str>) -> bool {
    folder.is_some_and(|f| {
        let f = f.to_lowercase();
        f.contains("backup") || f.contains("crashlog") || f.contains("recovery")
    })
}

fn nfc(s: &str) -> String {
    s.nfc().collect()
}

fn nfd(s: &str) -> String {
    s.nfd().collect()
}

/// `StringComparer.OrdinalIgnoreCase` as a map key.
fn name_key(s: &str) -> String {
    nfc(s).to_uppercase()
}

type IndexFuture = Shared<LocalBoxFuture<'static, Result<bool, DriveError>>>;
type UnitFuture = Shared<LocalBoxFuture<'static, ()>>;

#[derive(Default)]
struct State {
    folder_names: HashMap<String, Option<String>>,
    folder_names_dirty: bool,
    audio_by_id: HashMap<String, DriveFile>,
    audio_by_name: Rc<HashMap<String, Vec<DriveFile>>>,
    stored_index_load: Option<UnitFuture>,
    index_ready: Option<IndexFuture>,
    index_ok: bool,
    page_token: Option<String>,
    permission_id: Option<String>,
    built_at: Option<DateTimeOffset>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    crate::platform::check_ui_thread("drive");
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Google puts the useful part of a failure in the body ("File not found",
/// "insufficientPermissions"), so the message carries it.
fn failure(response: &http::Response, what: &str) -> DriveError {
    let mut body = response.text();
    if body.chars().count() > 400 {
        body = body.chars().take(400).collect::<String>() + "…";
    }
    let mut message = format!("{what}: HTTP {} {}", response.status, response.status_text);
    if !body.trim().is_empty() {
        message.push_str(" — ");
        message.push_str(&body);
    }
    // A rate limit says nothing about the sign-in.
    if matches!(response.status, 401 | 403) && !is_rate_limit(response.status, &response.text()) {
        DriveError::Auth(message)
    } else {
        DriveError::Request(message)
    }
}

async fn send(url: &str, token: &str) -> Result<Value, DriveError> {
    let mut response = http::get(url, token).await.map_err(DriveError::Network)?;
    for pause in RATE_LIMIT_PAUSES {
        if response.ok() || !is_rate_limit(response.status, &response.text()) {
            break;
        }
        browser::sleep(pause).await;
        response = http::get(url, token).await.map_err(DriveError::Network)?;
    }
    if !response.ok() {
        return Err(failure(&response, "Drive query failed"));
    }
    serde_json::from_slice(&response.body).map_err(|e| DriveError::Request(e.to_string()))
}

/// The file's content as text.
pub async fn download_text(file_id: &str, token: &str) -> Result<String, DriveError> {
    let response = http::get(&format!("{API}/files/{file_id}?alt=media"), token)
        .await
        .map_err(DriveError::Network)?;
    if !response.ok() {
        return Err(failure(
            &response,
            &format!("Downloading Drive file {file_id} failed"),
        ));
    }
    Ok(response.text())
}

fn str_field(v: &Value, name: &str) -> Option<String> {
    v.get(name).and_then(Value::as_str).map(str::to_owned)
}

fn read_file(f: &Value) -> DriveFile {
    DriveFile {
        id: str_field(f, "id").unwrap_or_default(),
        name: str_field(f, "name").unwrap_or_default(),
        mime_type: str_field(f, "mimeType").unwrap_or_default(),
        parents: f
            .get("parents")
            .and_then(Value::as_array)
            .map(|p| {
                p.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

async fn find_by_names(names: Vec<String>, token: &str) -> Result<Vec<DriveFile>, DriveError> {
    let mut distinct: Vec<String> = Vec::new();
    for n in names {
        if !distinct.contains(&n) {
            distinct.push(n);
        }
    }
    let queries = distinct.chunks(NAMES_PER_QUERY).map(|batch| async move {
        let conditions = batch
            .iter()
            .map(|n| format!("name = '{}'", n.replace('\'', "\\'")))
            .collect::<Vec<_>>()
            .join(" or ");
        let query = format!("mimeType contains 'audio/' and ({conditions})");
        let url = format!(
            "{API}/files?q={}&fields=files(id,name,mimeType,parents)&pageSize=1000",
            browser::escape_data(&query)
        );
        let json = send(&url, token).await?;
        let files = json.get("files").and_then(Value::as_array);
        Ok(files.map_or_else(Vec::new, |f| f.iter().map(read_file).collect()))
    });
    together(queries).await
}

/// Runs the requests [`AT_ONCE`] at a time and joins their files; the first failure ends it.
async fn together<F>(requests: impl IntoIterator<Item = F>) -> Result<Vec<DriveFile>, DriveError>
where
    F: Future<Output = Result<Vec<DriveFile>, DriveError>>,
{
    let mut answers = futures::stream::iter(requests).buffer_unordered(AT_ONCE);
    let mut all = Vec::new();
    while let Some(files) = answers.next().await {
        all.extend(files?);
    }
    Ok(all)
}

/// When Drive last received a new version of this file. `Ok(None)` when the
/// call failed for any reason but a dead token: a missing timestamp must not
/// fail the load.
pub async fn get_metadata(file_id: &str, token: &str) -> Result<Option<FileMeta>, DriveError> {
    match send(
        &format!("{API}/files/{file_id}?fields=id,name,modifiedTime"),
        token,
    )
    .await
    {
        Ok(json) => Ok(Some(FileMeta {
            modified_time: str_field(&json, "modifiedTime").and_then(|s| DateTimeOffset::parse(&s)),
        })),
        Err(DriveError::Auth(m)) => Err(DriveError::Auth(m)),
        Err(_) => Ok(None),
    }
}

/// Every file with this name, annotated with its folder, best first: live
/// installs before backups, highest "Traktor N.N.N" folder first, then newest.
pub async fn find_files_named(name: &str, token: &str) -> Result<Vec<NamedFile>, DriveError> {
    let query = format!("name = '{}' and trashed = false", name.replace('\'', "\\'"));
    let url = format!(
        "{API}/files?q={}&fields=files(id,name,modifiedTime,parents)&orderBy=modifiedTime desc&pageSize=100",
        browser::escape_data(&query)
    );
    let json = send(&url, token).await?;
    let Some(files) = json.get("files").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let raw: Vec<(String, String, Option<DateTimeOffset>, Option<String>)> = files
        .iter()
        .map(|f| {
            (
                str_field(f, "id").unwrap_or_default(),
                str_field(f, "name").unwrap_or_default(),
                str_field(f, "modifiedTime").and_then(|s| DateTimeOffset::parse(&s)),
                f.get("parents")
                    .and_then(Value::as_array)
                    .and_then(|p| p.first())
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            )
        })
        .collect();

    // All the folders at once, and from the stored index when it knows them.
    load_stored_index().await;
    let lookups = raw.iter().map(|(_, _, _, parent)| {
        let parent = parent.clone();
        let token = token.to_owned();
        async move {
            match parent {
                Some(p) => folder_name(&p, &token).await,
                None => Ok(None),
            }
        }
    });
    let folders = futures::future::join_all(lookups).await;
    let mut names = Vec::with_capacity(folders.len());
    for f in folders {
        names.push(f?);
    }
    save_learned_folder_names();

    let mut annotated: Vec<NamedFile> = raw
        .into_iter()
        .zip(names)
        .map(|((id, name, modified, _), folder)| NamedFile {
            traktor_version: parse_traktor_version(folder.as_deref()),
            is_backup: looks_like_backup(folder.as_deref()),
            id,
            name,
            modified_time: modified,
            folder_name: folder,
        })
        .collect();
    annotated.sort_by(|a, b| {
        a.is_backup
            .cmp(&b.is_backup)
            .then_with(|| {
                b.traktor_version
                    .unwrap_or((0, 0, 0))
                    .cmp(&a.traktor_version.unwrap_or((0, 0, 0)))
            })
            .then_with(|| {
                b.modified_time
                    .unwrap_or_else(DateTimeOffset::min_value)
                    .cmp(&a.modified_time.unwrap_or_else(DateTimeOffset::min_value))
            })
    });
    Ok(annotated)
}

async fn folder_name(folder_id: &str, token: &str) -> Result<Option<String>, DriveError> {
    if let Some(cached) = with(|s| s.folder_names.get(folder_id).cloned()) {
        return Ok(cached);
    }
    match send(&format!("{API}/files/{folder_id}?fields=name"), token).await {
        Ok(json) => {
            let name = str_field(&json, "name");
            with(|s| {
                s.folder_names_dirty |= name.is_some();
                s.folder_names.insert(folder_id.to_owned(), name.clone());
            });
            Ok(name)
        }
        Err(DriveError::Auth(m)) => Err(DriveError::Auth(m)),
        Err(_) => {
            with(|s| s.folder_names.insert(folder_id.to_owned(), None));
            Ok(None)
        }
    }
}

/// One `FileEntry` per track, in the order given, never a shared instance: two
/// tracks can share a filename, and aliasing them destroys one's metadata.
pub async fn resolve_tracks(tracks: &[Track], token: &str) -> Result<Vec<FileEntry>, DriveError> {
    let watch = Stopwatch::start();
    let by_name: Rc<HashMap<String, Vec<DriveFile>>> = if index_soon(token).await? {
        perf(
            "resolve.lookup",
            watch,
            Some(&format!("{} tracks, from the index", tracks.len())),
        );
        with(|s| Rc::clone(&s.audio_by_name))
    } else {
        // Drive's name = '...' is exact, and macOS may store a name NFD while
        // Traktor wrote it NFC: ask for both spellings and compare them as one.
        let names: Vec<String> = tracks
            .iter()
            .map(|t| browser::file_name(&t.path))
            .filter(|n| !n.is_empty())
            .flat_map(|n| [n.to_owned(), nfc(n), nfd(n)])
            .collect();
        let files = find_by_names(names, token).await?;
        let mut map: HashMap<String, Vec<DriveFile>> = HashMap::new();
        for f in files {
            map.entry(name_key(&f.name)).or_default().push(f);
        }
        // Without the index, telling apart the files that share a name takes their folders' names: all at once.
        let folders: HashSet<&String> = map
            .values()
            .filter(|same| same.len() > 1)
            .flatten()
            .flat_map(|f| &f.parents)
            .collect();
        let lookups = folders.into_iter().map(|id| async move {
            folder_name(id, token).await?;
            Ok(Vec::new())
        });
        together(lookups).await?;
        perf(
            "resolve.lookup",
            watch,
            Some(&format!("{} tracks, by name from Drive", tracks.len())),
        );
        Rc::new(map)
    };

    let mut result = Vec::with_capacity(tracks.len());
    for track in tracks {
        let mut entry = FileEntry {
            track: Some(track.clone()),
            ..FileEntry::default()
        };
        let file_name = browser::file_name(&track.path);
        if !file_name.is_empty()
            && let Some(candidates) = by_name.get(&name_key(file_name))
        {
            let chosen = if candidates.len() == 1 {
                candidates.first().cloned()
            } else {
                disambiguate(candidates, track, token).await?
            };
            if let Some(m) = chosen {
                entry.drive_file_id = m.id;
                entry.drive_file_name = m.name;
                entry.drive_file_mime_type = m.mime_type;
            }
        }
        result.push(entry);
    }
    save_learned_folder_names();
    Ok(result)
}

/// Several files share the name: prefer the one whose parent folder is named
/// like the track's own folder.
async fn disambiguate(
    candidates: &[DriveFile],
    track: &Track,
    token: &str,
) -> Result<Option<DriveFile>, DriveError> {
    let wanted = browser::folder_name(&track.path);
    if wanted.is_empty() {
        return Ok(candidates.first().cloned());
    }
    for candidate in candidates {
        for parent in &candidate.parents {
            if folder_name(parent, token)
                .await?
                .is_some_and(|n| n.to_uppercase() == wanted.to_uppercase())
            {
                return Ok(Some(candidate.clone()));
            }
        }
    }
    Ok(candidates.first().cloned())
}

/* ---------- the index ---------- */

/// Starts loading the index without waiting for it, alongside the collection.
pub fn start_index(token: &str) {
    let token = token.to_owned();
    crate::platform::spawn(async move {
        let _ = ensure_index(&token).await;
    });
}

/// [`ensure_index`], but false when it is not ready within [`INDEX_GRACE`]; it goes on being built.
async fn index_soon(token: &str) -> Result<bool, DriveError> {
    start_index(token);
    let index = std::pin::pin!(ensure_index(token));
    let grace = std::pin::pin!(browser::sleep(INDEX_GRACE));
    match futures::future::select(index, grace).await {
        Either::Left((ready, _)) => ready,
        Either::Right(_) => Ok(false),
    }
}

/// True when every name lookup can be answered from memory.
async fn ensure_index(token: &str) -> Result<bool, DriveError> {
    let task = with(|s| {
        s.index_ready
            .get_or_insert_with(|| {
                let token = token.to_owned();
                async move { build_or_refresh_index(token).await }
                    .boxed_local()
                    .shared()
            })
            .clone()
    });
    match task.await {
        Ok(ok) => {
            with(|s| s.index_ok = ok);
            Ok(ok)
        }
        Err(e) => {
            with(|s| s.index_ready = None); // try again with the next token
            Err(e)
        }
    }
}

/// Only the IndexedDB read, so a folder lookup can use it before Drive answers.
async fn load_stored_index() {
    let task = with(|s| {
        s.stored_index_load
            .get_or_insert_with(|| read_stored_index().boxed_local().shared())
            .clone()
    });
    task.await;
}

async fn build_or_refresh_index(token: String) -> Result<bool, DriveError> {
    let watch = Stopwatch::start();
    let outcome = async {
        load_stored_index().await;
        let about = about_permission_id(token.clone()).boxed_local().shared();

        let (page_token, built_at) = with(|s| (s.page_token.clone(), s.built_at));
        let fresh = built_at.is_some_and(|b| {
            let age = (browser::epoch_ms() - b.0.timestamp_millis() as f64) / 1000.0;
            age < INDEX_MAX_AGE_SECONDS as f64
        });
        if let Some(page_token) = page_token.filter(|_| fresh) {
            // Speculatively in parallel with the account check: one round trip, not two.
            let changes = read_changes(page_token.clone(), token.clone())
                .boxed_local()
                .shared();
            let changes_running = changes.clone();
            crate::platform::spawn(async move {
                let _ = changes_running.await;
            });
            let me = about.clone().await?;
            if me == with(|s| s.permission_id.clone()) {
                let (applied, next) = changes.await?;
                let moved = next != page_token;
                with(|s| s.page_token = Some(next));
                if applied > 0 {
                    rebuild_name_map();
                }
                if applied > 0 || moved {
                    save_index().await;
                }
                let count = with(|s| s.audio_by_id.len());
                perf(
                    "index.refresh",
                    watch,
                    Some(&format!("{count} files, {applied} changes")),
                );
                return Ok(true);
            }
            // Another account's index: let its speculative refresh finish, so it
            // cannot write into the rebuilt one, then start over.
            let _ = changes.await;
        }

        build_index(&token, about).await?;
        let (files, folders) = with(|s| (s.audio_by_id.len(), s.folder_names.len()));
        perf(
            "index.build",
            watch,
            Some(&format!("{files} files, {folders} folders")),
        );
        Ok(true)
    }
    .await;

    match outcome {
        Ok(v) => Ok(v),
        Err(DriveError::Auth(m)) => Err(DriveError::Auth(m)),
        Err(e) => {
            // Not fatal: playlists fall back to asking Drive by name.
            browser::log(&format!(
                "[DriveIndex] unavailable, falling back to name lookups: {e}"
            ));
            Ok(false)
        }
    }
}

async fn build_index(
    token: &str,
    about: Shared<LocalBoxFuture<'static, Result<Option<String>, DriveError>>>,
) -> Result<(), DriveError> {
    // The start token first: anything that changes while the listing runs is
    // then still reported by the next refresh.
    let start = send(
        &format!("{API}/changes/startPageToken?fields=startPageToken"),
        token,
    )
    .await?;
    let page_token = str_field(&start, "startPageToken");

    let (audio, folders) = futures::future::join(
        list_all(
            "mimeType contains 'audio/' and trashed = false",
            "id,name,mimeType,parents",
            token,
        ),
        list_all(
            &format!("mimeType = '{FOLDER_MIME}' and trashed = false"),
            "id,name",
            token,
        ),
    )
    .await;
    let (audio, folders) = (audio?, folders?);
    with(|s| {
        s.audio_by_id.clear();
        for f in audio {
            s.audio_by_id.insert(f.id.clone(), f);
        }
        for f in folders {
            s.folder_names.insert(f.id, Some(f.name));
        }
    });
    let cpu = Stopwatch::start();
    let permission_id = about.await?;
    with(|s| {
        s.permission_id = permission_id;
        s.page_token = page_token;
        s.built_at = DateTimeOffset::parse(&iso_now());
    });
    rebuild_name_map();
    perf("index.build.map", cpu, None);
    save_index().await;
    perf("index.build.save", cpu, None);
    Ok(())
}

fn iso_now() -> String {
    crate::platform::iso_now()
}

async fn list_all(query: &str, fields: &str, token: &str) -> Result<Vec<DriveFile>, DriveError> {
    let parts = split_by_date(query);
    together(parts.iter().map(|part| list_part(part, fields, token))).await
}

/// One listing, page by page.
async fn list_part(query: &str, fields: &str, token: &str) -> Result<Vec<DriveFile>, DriveError> {
    let mut all = Vec::new();
    let mut next: Option<String> = None;
    loop {
        let mut url = format!(
            "{API}/files?q={}&fields=nextPageToken,files({fields})&pageSize=1000",
            browser::escape_data(query)
        );
        if let Some(n) = &next {
            url.push_str("&pageToken=");
            url.push_str(&browser::escape_data(n));
        }
        let json = send(&url, token).await?;
        if let Some(files) = json.get("files").and_then(Value::as_array) {
            all.extend(files.iter().map(read_file));
        }
        next = str_field(&json, "nextPageToken");
        if next.is_none() {
            return Ok(all);
        }
    }
}

async fn about_permission_id(token: String) -> Result<Option<String>, DriveError> {
    let json = send(&format!("{API}/about?fields=user(permissionId)"), &token).await?;
    Ok(json
        .get("user")
        .and_then(|u| u.get("permissionId"))
        .and_then(Value::as_str)
        .map(str::to_owned))
}

/// Applies Drive's change feed since `page_token`: how many changes touched the
/// index, and the token to start from next time.
async fn read_changes(page_token: String, token: String) -> Result<(usize, String), DriveError> {
    let mut applied = 0;
    let mut next = page_token;
    loop {
        let url = format!(
            "{API}/changes?pageToken={}&pageSize=1000&includeRemoved=true&fields=nextPageToken,newStartPageToken,changes(fileId,removed,file(id,name,mimeType,parents,trashed))",
            browser::escape_data(&next)
        );
        let json = send(&url, &token).await?;
        let changes = json
            .get("changes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        with(|s| {
            for change in &changes {
                let Some(id) = str_field(change, "fileId") else {
                    continue;
                };
                let removed = change
                    .get("removed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let file = change.get("file");
                let trashed = file
                    .and_then(|f| f.get("trashed"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if s.audio_by_id.remove(&id).is_some() {
                    applied += 1;
                }
                let Some(file) = file.filter(|_| !removed && !trashed) else {
                    continue;
                };
                let entry = read_file(file);
                if entry.mime_type == FOLDER_MIME {
                    s.folder_names.insert(entry.id, Some(entry.name)); // a renamed folder
                } else if entry.mime_type.starts_with("audio/") {
                    s.audio_by_id.insert(entry.id.clone(), entry);
                    applied += 1;
                }
            }
        });
        if let Some(more) = str_field(&json, "nextPageToken") {
            next = more;
            continue;
        }
        let new_start = str_field(&json, "newStartPageToken").unwrap_or(next);
        return Ok((applied, new_start));
    }
}

fn rebuild_name_map() {
    with(|s| {
        let mut map: HashMap<String, Vec<DriveFile>> = HashMap::new();
        for f in s.audio_by_id.values() {
            map.entry(name_key(&f.name)).or_default().push(f.clone());
        }
        s.audio_by_name = Rc::new(map);
    });
}

/// Stored compactly, `[id, name, mimeType, parent, parent…]` per file. Field
/// names as `System.Text.Json` wrote them, so either client reads the other's.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StoredIndex {
    v: i32,
    permission_id: Option<String>,
    page_token: String,
    built_at: DateTimeOffset,
    files: Vec<Vec<String>>,
    folders: HashMap<String, String>,
}

async fn read_stored_index() {
    let watch = Stopwatch::start();
    let Some(raw) = cache::get_bytes(INDEX_KEY).await.filter(|r| !r.is_empty()) else {
        return;
    };
    let Ok(stored) = serde_json::from_slice::<StoredIndex>(&raw) else {
        return; // unreadable: rebuilt from Drive
    };
    if stored.v != 1 {
        return;
    }
    let count = with(|s| {
        for f in stored.files.into_iter().filter(|f| f.len() >= 3) {
            let mut it = f.into_iter();
            let (Some(id), Some(name), Some(mime_type)) = (it.next(), it.next(), it.next()) else {
                continue;
            };
            s.audio_by_id.insert(
                id.clone(),
                DriveFile {
                    id,
                    name,
                    mime_type,
                    parents: it.collect(),
                },
            );
        }
        for (id, name) in stored.folders {
            s.folder_names.entry(id).or_insert(Some(name));
        }
        s.permission_id = stored.permission_id;
        s.page_token = Some(stored.page_token);
        s.built_at = Some(stored.built_at);
        s.audio_by_id.len()
    });
    rebuild_name_map();
    perf("index.stored", watch, Some(&format!("{count} files")));
}

async fn save_index() {
    let stored = with(|s| {
        let page_token = s.page_token.clone()?;
        Some(StoredIndex {
            v: 1,
            permission_id: s.permission_id.clone(),
            page_token,
            built_at: s.built_at.unwrap_or_else(DateTimeOffset::min_value),
            files: s
                .audio_by_id
                .values()
                .map(|f| {
                    let mut row = vec![f.id.clone(), f.name.clone(), f.mime_type.clone()];
                    row.extend(f.parents.iter().cloned());
                    row
                })
                .collect(),
            folders: s
                .folder_names
                .iter()
                .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
                .collect(),
        })
    });
    if let Some(stored) = stored
        && let Ok(bytes) = serde_json::to_vec(&stored)
    {
        cache::set_bytes(INDEX_KEY, &bytes).await;
    }
}

/// Folder names learned one at a time go into the stored index too, once per
/// batch of lookups, and only once the index itself is in place.
fn save_learned_folder_names() {
    let due = with(|s| {
        if s.folder_names_dirty && s.index_ok {
            s.folder_names_dirty = false;
            true
        } else {
            false
        }
    });
    if due {
        crate::platform::spawn(save_index());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_traktor_versions_from_folder_names() {
        assert_eq!(
            parse_traktor_version(Some("Traktor 4.4.1")),
            Some((4, 4, 1))
        );
        assert_eq!(parse_traktor_version(Some("traktor 3")), Some((3, 0, 0)));
        assert_eq!(parse_traktor_version(Some("Backup")), None);
        assert_eq!(parse_traktor_version(None), None);
    }

    #[test]
    fn spots_backup_folders() {
        assert!(looks_like_backup(Some("Backup")));
        assert!(looks_like_backup(Some("CrashLogs")));
        assert!(!looks_like_backup(Some("Traktor 4.4.1")));
    }

    #[test]
    fn describes_a_candidate() {
        let f = NamedFile {
            id: "x".into(),
            name: "collection.nml".into(),
            modified_time: DateTimeOffset::parse("2026-07-27T10:00:00Z"),
            folder_name: Some("Traktor 4.4.1".into()),
            traktor_version: Some((4, 4, 1)),
            is_backup: false,
        };
        assert_eq!(
            f.describe(),
            "Traktor 4.4.1/collection.nml  [Traktor 4.4.1]  modified 2026-07-27"
        );
    }

    #[test]
    fn names_compare_across_normal_forms_and_case() {
        assert_eq!(
            name_key("Cafe\u{301} Noir.wav"),
            name_key("CAF\u{e9} noir.WAV")
        );
    }
}
