//! The Drive calls the web app makes to find and read the collection (`DriveService.cs`,
//! `DriveService.Index.cs`, `CollectionService.FetchCollectionTextAsync`), with the access token in a
//! header, never in the URL.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::thread;
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use regex::Regex;
use serde_json::Value;
use tgd_core::drive_query::{is_rate_limit, split_by_date};
use unicode_normalization::UnicodeNormalization;

use crate::TgdError;
use crate::http::{Http, HttpRequest};

pub const DEFAULT_API_BASE: &str = "https://www.googleapis.com";
pub const COLLECTION_FILE_NAME: &str = "collection.nml";
pub const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
/// The id the app shipped with: only a last resort when no file is found by name.
pub const LEGACY_COLLECTION_FILE_ID: &str = "1yqP8GXUb9qLV8gXRLpvKpyy7DDY7CqAC";

/// Folder lookups in flight together: Drive refuses bursts.
const LOOKUPS_AT_ONCE: usize = 8;

#[allow(clippy::expect_used)]
static TRAKTOR_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)traktor\D*(\d+)(?:\.(\d+))?(?:\.(\d+))?").expect("literal pattern")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub parents: Vec<String>,
    pub modified_time: Option<String>,
}

impl DriveFile {
    fn from_json(f: &Value) -> Option<Self> {
        let s = |k: &str| f.get(k).and_then(Value::as_str).map(str::to_owned);
        Some(Self {
            id: s("id")?,
            name: s("name").unwrap_or_default(),
            mime_type: s("mimeType").unwrap_or_default(),
            parents: f
                .get("parents")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            modified_time: s("modifiedTime"),
        })
    }
}

/// A `collection.nml` found by name, placed in its folder (`DriveService.NamedFile`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub file: DriveFile,
    pub folder_name: Option<String>,
    pub traktor_version: Option<(u32, u32, u32)>,
    pub is_backup: bool,
}

impl Candidate {
    #[must_use]
    pub fn new(file: DriveFile, folder_name: Option<String>) -> Self {
        Self {
            traktor_version: parse_traktor_version(folder_name.as_deref()),
            is_backup: looks_like_backup(folder_name.as_deref()),
            folder_name,
            file,
        }
    }
}

/// "Traktor 4.4.1" → (4, 4, 1).
#[must_use]
pub fn parse_traktor_version(folder_name: Option<&str>) -> Option<(u32, u32, u32)> {
    let m = TRAKTOR_FOLDER.captures(folder_name?)?;
    let part = |i| {
        m.get(i)
            .map_or(Some(0), |g: regex::Match<'_>| g.as_str().parse().ok())
    };
    Some((part(1)?, part(2)?, part(3)?))
}

#[must_use]
pub fn looks_like_backup(folder_name: Option<&str>) -> bool {
    folder_name.is_some_and(|f| {
        let f = f.to_lowercase();
        ["backup", "crashlog", "recovery"]
            .iter()
            .any(|w| f.contains(w))
    })
}

fn modified(c: &Candidate) -> Option<DateTime<FixedOffset>> {
    c.file
        .modified_time
        .as_deref()
        .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
}

/// Best first: live installs before backups, then the highest Traktor version, then the newest.
/// A backup is often touched more recently than the live collection, so modified time comes last.
pub fn rank(candidates: &mut [Candidate]) {
    candidates.sort_by(|a, b| {
        a.is_backup
            .cmp(&b.is_backup)
            .then_with(|| {
                b.traktor_version
                    .unwrap_or_default()
                    .cmp(&a.traktor_version.unwrap_or_default())
            })
            .then_with(|| match (modified(a), modified(b)) {
                (Some(x), Some(y)) => y.cmp(&x),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            })
    });
}

/// NFC, compared without case: a file synced from macOS can be stored NFD while Traktor wrote NFC.
#[must_use]
pub fn name_key(name: &str) -> String {
    name.nfc().collect::<String>().to_lowercase()
}

/// Every audio file by name and every folder's name (`DriveService.Index.cs`, held in memory only).
#[derive(Debug, Default, Clone)]
pub struct DriveIndex {
    pub audio_by_name: HashMap<String, Vec<DriveFile>>,
    pub folder_names: HashMap<String, String>,
}

impl DriveIndex {
    #[must_use]
    pub fn new(audio: Vec<DriveFile>, folders: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut audio_by_name: HashMap<String, Vec<DriveFile>> = HashMap::new();
        for f in audio {
            audio_by_name.entry(name_key(&f.name)).or_default().push(f);
        }
        Self {
            audio_by_name,
            folder_names: folders.into_iter().collect(),
        }
    }

    /// The Drive file for a track path: by file name, and when several share it, the one whose
    /// parent folder has the name of the track's own folder (`DisambiguateAsync`).
    #[must_use]
    pub fn resolve(&self, track_path: &str) -> Option<&DriveFile> {
        let mut segments = track_path.rsplit('/');
        let file_name = segments.next().filter(|n| !n.is_empty())?;
        let candidates = self.audio_by_name.get(&name_key(file_name))?;
        if candidates.len() == 1 {
            return candidates.first();
        }
        let wanted = segments.next().filter(|f| !f.is_empty());
        wanted
            .and_then(|wanted| {
                candidates.iter().find(|c| {
                    c.parents.iter().any(|p| {
                        self.folder_names
                            .get(p)
                            .is_some_and(|n| n.eq_ignore_ascii_case(wanted))
                    })
                })
            })
            .or_else(|| candidates.first())
    }
}

pub struct Drive<'a> {
    pub http: &'a dyn Http,
    pub base: &'a str,
    pub token: &'a str,
}

impl Drive<'_> {
    fn get_json(&self, path_and_query: &str, what: &str) -> Result<Value, TgdError> {
        let send = || {
            self.http
                .send(HttpRequest::get(format!("{}{path_and_query}", self.base)).bearer(self.token))
                .map_err(|detail| TgdError::Network { detail })
        };
        let mut response = send()?;
        for pause_ms in [500, 1000, 3000] {
            if !is_rate_limit(response.status, &String::from_utf8_lossy(&response.body)) {
                break;
            }
            thread::sleep(Duration::from_millis(pause_ms));
            response = send()?;
        }
        check(response.status, what)?;
        response.json().ok_or_else(|| TgdError::Collection {
            detail: format!("{what}: Drive answered something other than JSON"),
        })
    }

    fn files_query(query: &str, fields: &str, extra: &str) -> String {
        let q: String = form_urlencoded::byte_serialize(query.as_bytes()).collect();
        let f: String = form_urlencoded::byte_serialize(fields.as_bytes()).collect();
        format!("/drive/v3/files?q={q}&fields={f}{extra}")
    }

    /// Every file `query` matches, listed in parts by date, all at once.
    fn list_all(&self, query: &str, fields: &str) -> Result<Vec<DriveFile>, TgdError> {
        let parts = split_by_date(query);
        let lists = thread::scope(|scope| {
            let lists: Vec<_> = parts
                .iter()
                .map(|part| scope.spawn(move || self.list_part(part, fields)))
                .collect();
            lists.into_iter().map(join).collect::<Vec<_>>()
        });
        // A file saved while the listing runs can move from one part to another and come twice.
        let mut seen = HashSet::new();
        let mut all = Vec::new();
        for files in lists {
            all.extend(files?.into_iter().filter(|f| seen.insert(f.id.clone())));
        }
        Ok(all)
    }

    /// One listing, page by page.
    fn list_part(&self, query: &str, fields: &str) -> Result<Vec<DriveFile>, TgdError> {
        let mut all = Vec::new();
        let mut next: Option<String> = None;
        loop {
            let page = next.as_deref().map_or_else(String::new, |t| {
                format!(
                    "&pageToken={}",
                    form_urlencoded::byte_serialize(t.as_bytes()).collect::<String>()
                )
            });
            let json = self.get_json(
                &Self::files_query(
                    query,
                    &format!("nextPageToken,files({fields})"),
                    &format!("&pageSize=1000{page}"),
                ),
                "Listing Drive files",
            )?;
            if let Some(files) = json.get("files").and_then(Value::as_array) {
                all.extend(files.iter().filter_map(DriveFile::from_json));
            }
            next = json
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if next.is_none() {
                return Ok(all);
            }
        }
    }

    /// Every audio file, as `BuildIndexAsync` lists them.
    pub fn audio(&self) -> Result<Vec<DriveFile>, TgdError> {
        self.list_all(
            "mimeType contains 'audio/' and trashed = false",
            "id,name,mimeType,parents",
        )
    }

    /// Every folder's id and name.
    pub fn folders(&self) -> Result<Vec<(String, String)>, TgdError> {
        let folders = self.list_all(
            &format!("mimeType = '{FOLDER_MIME}' and trashed = false"),
            "id,name",
        )?;
        Ok(folders.into_iter().map(|f| (f.id, f.name)).collect())
    }

    /// Every `collection.nml`, placed in its folder and ranked best first (`FindFilesNamedAsync`).
    /// The folders are asked for by id, [`LOOKUPS_AT_ONCE`] at a time, so this waits for no listing.
    pub fn collection_candidates(&self) -> Result<Vec<Candidate>, TgdError> {
        let query = format!(
            "name = '{}' and trashed = false",
            COLLECTION_FILE_NAME.replace('\'', "\\'")
        );
        let json = self.get_json(
            &Self::files_query(
                &query,
                "files(id,name,modifiedTime,parents)",
                "&orderBy=modifiedTime%20desc&pageSize=100",
            ),
            "Finding collection.nml",
        )?;
        let files: Vec<DriveFile> = json
            .get("files")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(DriveFile::from_json).collect())
            .unwrap_or_default();
        // A single file needs no ranking, so no folder either.
        let mut parents: Vec<&str> = if files.len() > 1 {
            files
                .iter()
                .filter_map(|f| f.parents.first().map(String::as_str))
                .collect()
        } else {
            Vec::new()
        };
        parents.sort_unstable();
        parents.dedup();
        let mut names: HashMap<&str, String> = HashMap::new();
        for chunk in parents.chunks(LOOKUPS_AT_ONCE) {
            let found = thread::scope(|scope| {
                let lookups: Vec<_> = chunk
                    .iter()
                    .map(|id| scope.spawn(move || self.folder_name(id)))
                    .collect();
                lookups.into_iter().map(join).collect::<Vec<_>>()
            });
            for (id, name) in chunk.iter().zip(found) {
                if let Some(name) = name? {
                    names.insert(id, name);
                }
            }
        }
        let mut candidates: Vec<Candidate> = files
            .iter()
            .map(|file| {
                let folder = file.parents.first().and_then(|p| names.get(p.as_str()));
                Candidate::new(file.clone(), folder.cloned())
            })
            .collect();
        rank(&mut candidates);
        Ok(candidates)
    }

    fn folder_name(&self, folder_id: &str) -> Result<Option<String>, TgdError> {
        let id = percent_encoding::utf8_percent_encode(folder_id, crate::URI_DATA);
        match self.get_json(
            &format!("/drive/v3/files/{id}?fields=name"),
            "Folder lookup",
        ) {
            Ok(json) => Ok(json.get("name").and_then(Value::as_str).map(str::to_owned)),
            Err(e @ TgdError::DriveUnauthorized) => Err(e),
            // A folder that cannot be named only weakens the ranking.
            Err(_) => Ok(None),
        }
    }

    /// The file's bytes (`DownloadTextAsync`).
    pub fn download(&self, file_id: &str) -> Result<Vec<u8>, TgdError> {
        let id = percent_encoding::utf8_percent_encode(file_id, crate::URI_DATA);
        let response = self
            .http
            .send(
                HttpRequest::get(format!("{}/drive/v3/files/{id}?alt=media", self.base))
                    .bearer(self.token),
            )
            .map_err(|detail| TgdError::Network { detail })?;
        check(response.status, "Downloading collection.nml")?;
        Ok(response.body)
    }
}

/// A scoped thread's result; a panic in it goes on here.
pub fn join<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn check(status: u16, what: &str) -> Result<(), TgdError> {
    match status {
        200..=299 => Ok(()),
        401 | 403 => Err(TgdError::DriveUnauthorized),
        404 => Err(TgdError::NotFound),
        s => Err(TgdError::Collection {
            detail: format!("{what}: Drive answered HTTP {s}"),
        }),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn file(id: &str, name: &str, parent: &str, modified: Option<&str>) -> DriveFile {
        DriveFile {
            id: id.into(),
            name: name.into(),
            mime_type: "audio/wav".into(),
            parents: vec![parent.into()],
            modified_time: modified.map(str::to_owned),
        }
    }

    #[test]
    fn traktor_versions_and_backups() {
        for (folder, version) in [
            (Some("Traktor 4.4.1"), Some((4, 4, 1))),
            (Some("Traktor 3.11"), Some((3, 11, 0))),
            (Some("traktor4"), Some((4, 0, 0))),
            (Some("Backup"), None),
            (None, None),
        ] {
            assert_eq!(parse_traktor_version(folder), version, "{folder:?}");
        }
        assert!(looks_like_backup(Some("Traktor Backup")));
        assert!(looks_like_backup(Some("CrashLogs")));
        assert!(!looks_like_backup(Some("Traktor 4.4.1")));
    }

    #[test]
    fn the_live_highest_version_wins_over_a_newer_backup() {
        // drive-mock.ts's COLLECTION_CANDIDATES: the backup is the newest on purpose.
        let mut c = vec![
            Candidate::new(
                file(
                    "nml-backup",
                    "collection.nml",
                    "b",
                    Some("2026-08-15T10:00:00.000Z"),
                ),
                Some("Backup".into()),
            ),
            Candidate::new(
                file(
                    "nml-v3",
                    "collection.nml",
                    "3",
                    Some("2024-01-01T10:00:00.000Z"),
                ),
                Some("Traktor 3.11.1".into()),
            ),
            Candidate::new(
                file(
                    "nml-v441",
                    "collection.nml",
                    "4",
                    Some("2026-07-27T10:00:00.000Z"),
                ),
                Some("Traktor 4.4.1".into()),
            ),
            Candidate::new(
                file(
                    "nml-v40",
                    "collection.nml",
                    "0",
                    Some("2025-06-01T10:00:00.000Z"),
                ),
                Some("Traktor 4.0.0".into()),
            ),
        ];
        rank(&mut c);
        let ids: Vec<&str> = c.iter().map(|c| c.file.id.as_str()).collect();
        assert_eq!(ids, ["nml-v441", "nml-v40", "nml-v3", "nml-backup"]);
    }

    #[test]
    fn same_named_files_are_told_apart_by_their_folder() {
        let index = DriveIndex::new(
            vec![
                file("drive-alpha-sets", "alpha.wav", "folder-sets", None),
                file("drive-alpha-archive", "alpha.wav", "folder-archive", None),
                file("drive-cafe", "Caf\u{e9} Noir.wav", "folder-gig", None),
            ],
            [
                ("folder-sets".to_owned(), "Sets".to_owned()),
                ("folder-archive".to_owned(), "Archive".to_owned()),
            ],
        );
        assert_eq!(
            index.resolve("Music/Archive/alpha.wav").unwrap().id,
            "drive-alpha-archive"
        );
        assert_eq!(
            index.resolve("Music/Sets/alpha.wav").unwrap().id,
            "drive-alpha-sets"
        );
        // An unknown folder falls back to the first.
        assert_eq!(
            index.resolve("Elsewhere/alpha.wav").unwrap().id,
            "drive-alpha-sets"
        );
        // NFD in the collection, NFC in Drive, and case.
        assert_eq!(
            index.resolve("Music/Gig/CAFE\u{301} noir.wav").unwrap().id,
            "drive-cafe"
        );
        assert!(index.resolve("Music/Gig/").is_none());
        assert!(index.resolve("Music/Gig/missing.wav").is_none());
    }
}
