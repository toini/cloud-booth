//! `DiscoverService`: track discovery for the Discover view (ADR 20261025-54).
//! Seeds from the collection, Bandcamp releases fetched on Toni's action, the
//! Listen queue, triage, watermarks and the shortlist. State lives in
//! [`discover_store`]; the domain logic is `tgd_core::discover`.
//!
//! Runs (refresh, add & search) outlive the page that started them, as the
//! .NET singleton's tasks did, so they are spawned with `spawn_local`, never
//! with a component's `spawn`.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use chrono::{NaiveDate, Utc};
use futures::future::LocalBoxFuture;
use indexmap::IndexMap;
use tgd_core::discover::api::{Release, ReleaseRef};
use tgd_core::discover::genres;
use tgd_core::discover::names;
use tgd_core::discover::queue::{self, OwnedIndex, QueueItem, ReleaseInfo, ReleaseTrack};
use tgd_core::discover::seed_finder::{
    self, CollectionTrack, PlaylistSeeds, SeedCandidate, SeedKind, SeedOrigin, seed_key,
};
use tgd_core::discover::starter::StarterFile;
use tgd_core::discover::state::{
    Decision, DiscoverEvent, Pass1, Seed, TrackState, before_watermark, url_track_key,
};
use tgd_core::models::track_date;
use tgd_core::nml::Collection;
use tgd_core::time::DateTimeOffset;

use crate::browser;
use crate::http;
use crate::notify;
use crate::services::collection;
use crate::services::discover_api;
use crate::services::discover_store::{self, SaveStatus, with_state};
use crate::services::drive::DriveError;

/// How many release pages one refresh may fetch for a seed with no watermark (spike S1).
pub const RELEASES_PER_STEP: usize = 10;
/// The server spaces Bandcamp requests this far apart (`PoliteFetcher`), for time estimates.
pub const SECONDS_PER_REQUEST: usize = 2;
/// The server's daily request cap, when /api/discover/status cannot say.
pub const DEFAULT_DAILY_CAP: i32 = 500;
/// Most requests one seed can cost per refresh: its release list and one step of release pages.
pub const MAX_REQUESTS_PER_SEED: usize = 1 + RELEASES_PER_STEP;
pub const NO_URL_MESSAGE: &str =
    "no Bandcamp URL, so it is never searched. Set one under Seeds, or mark it “not on Bandcamp”";

const RELEASE_CACHE_KEY: &str = "discover:releases:v1";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SeedProgress {
    pub busy: bool,
    pub message: Option<String>,
    pub error: Option<String>,
    pub listed: usize,
    pub walked: usize,
    pub refs: Vec<ReleaseRef>,
    pub refreshed: bool,
    pub error_status: Option<u16>,
    /// Release pages read by the current step (at most [`RELEASES_PER_STEP`]).
    pub fetched_this_step: usize,
    /// The last walk stopped at a release on or before the watermark: everything older is heard.
    pub stopped_at_watermark: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutcomeKind {
    Queued,
    NothingNew,
    NotOnBandcamp,
    NotAdded,
    Error,
}

impl OutcomeKind {
    /// The C# enum's name, as `data-result-kind` shows it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::NothingNew => "NothingNew",
            Self::NotOnBandcamp => "NotOnBandcamp",
            Self::NotAdded => "NotAdded",
            Self::Error => "Error",
        }
    }
}

/// What one seed's refresh (or add) came to, in words, so a refresh is never a silent no-op.
#[derive(Clone, Debug, PartialEq)]
pub struct SeedOutcome {
    pub name: String,
    pub kind: OutcomeKind,
    pub text: String,
    pub cap_spent: bool,
}

impl SeedOutcome {
    fn new(name: &str, kind: OutcomeKind, text: String) -> Self {
        Self {
            name: name.to_owned(),
            kind,
            text,
            cap_spent: false,
        }
    }
}

/// One "Refresh seeds", "Refresh" or "Add & search": progress while it runs, then a result per seed.
#[derive(Clone, Debug, PartialEq)]
pub struct RefreshRun {
    pub genre: String,
    pub title: String,
    pub total: usize,
    pub done: usize,
    pub current: Option<String>,
    pub detail: Option<String>,
    /// The seed whose progress is the current one, for the time estimate.
    pub current_seed: Option<String>,
    pub requests: usize,
    pub running: bool,
    pub started_at_ms: f64,
    pub results: Vec<SeedOutcome>,
}

#[derive(Clone, Debug)]
enum Load {
    NotStarted,
    Loading,
    Loaded,
    Failed(DriveError),
}

struct Service {
    load: Load,
    tracks: Rc<Vec<CollectionTrack>>,
    by_playlist: HashMap<String, Vec<CollectionTrack>>,
    playlists: IndexMap<String, (String, String)>,
    known_urls: HashMap<String, String>,
    /// By URL, ignoring case. A release read from a track page sits under both URLs.
    releases: IndexMap<String, ReleaseInfo>,
    progress: HashMap<String, SeedProgress>,
    owned: Rc<OwnedIndex>,
    runs: HashMap<String, RefreshRun>,
    /// The genre of the run that is going.
    active: Option<String>,
}

thread_local! {
    static SERVICE: RefCell<Service> = RefCell::new(Service {
        load: Load::NotStarted,
        tracks: Rc::new(Vec::new()),
        by_playlist: HashMap::new(),
        playlists: IndexMap::new(),
        known_urls: HashMap::new(),
        releases: IndexMap::new(),
        progress: HashMap::new(),
        owned: Rc::new(OwnedIndex::default()),
        runs: HashMap::new(),
        active: None,
    });
}

/// A short borrow: never call JS or another service inside `f`.
fn with<R>(f: impl FnOnce(&mut Service) -> R) -> R {
    SERVICE.with(|s| f(&mut s.borrow_mut()))
}

fn changed() {
    notify::discover_changed();
}

fn upper(s: &str) -> String {
    s.to_uppercase()
}

/// `StringComparer.OrdinalIgnoreCase`-ish ordering for names.
#[must_use]
pub fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    upper(a).cmp(&upper(b))
}

#[must_use]
pub fn plural(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/* ---------- loading ---------- */

/// `EnsureLoadedAsync`: loads once; later callers wait for that load. A failed
/// load stays failed, as the .NET client's cached task did.
pub async fn ensure_loaded() -> Result<(), DriveError> {
    loop {
        let start = with(|s| match &s.load {
            Load::NotStarted => {
                s.load = Load::Loading;
                Some(true)
            }
            Load::Loading => None,
            Load::Loaded => Some(false),
            Load::Failed(_) => Some(false),
        });
        match start {
            Some(true) => {
                let result = load().await;
                with(|s| {
                    s.load = match &result {
                        Ok(()) => Load::Loaded,
                        Err(e) => Load::Failed(e.clone()),
                    }
                });
                changed();
                return result;
            }
            Some(false) => {
                return match with(|s| s.load.clone()) {
                    Load::Failed(e) => Err(e),
                    _ => Ok(()),
                };
            }
            None => browser::sleep(Duration::from_millis(30)).await,
        }
    }
}

/// Whether Discover has read the log (CrateNav shows nothing before).
#[must_use]
pub fn is_loaded() -> bool {
    with(|s| matches!(s.load, Load::Loaded))
}

async fn load() -> Result<(), DriveError> {
    let c = collection::get_collection().await?;
    build_from_collection(&c);
    load_release_cache();
    discover_store::load().await;
    apply_starter().await;
    let releases: Vec<ReleaseInfo> = with(|s| distinct_releases(&s.releases));
    for r in &releases {
        resolve_url_tracks(r);
    }
    changed();
    Ok(())
}

/// The starter list (discover/starter.json), once. Only after Drive was read:
/// with an unreadable log there is no telling whether it was applied on
/// another device, and applying it again could undo a change made there.
async fn apply_starter() {
    if !matches!(
        discover_store::status(),
        SaveStatus::Saved | SaveStatus::Pending
    ) {
        return;
    }
    let Ok(response) = http::send("GET", "discover/starter.json", None, None).await else {
        return;
    };
    if !response.ok() {
        return;
    }
    let Some(starter) = StarterFile::parse(&response.text()) else {
        return;
    };
    let events = with_state(|state| starter.events_for(state));
    for e in events {
        discover_store::append(e);
    }
}

fn distinct_releases(releases: &IndexMap<String, ReleaseInfo>) -> Vec<ReleaseInfo> {
    let mut seen = HashSet::new();
    releases
        .values()
        .filter(|r| seen.insert(r.url.clone()))
        .cloned()
        .collect()
}

/// Tracks known only by URL (starter list, imports) get their real title and
/// artist once their release page has been read.
fn resolve_url_tracks(release: &ReleaseInfo) {
    for track in &release.tracks {
        let Some(url) = &track.track_url else {
            continue;
        };
        let key = url_track_key(url);
        let known_label = with_state(|s| {
            s.tracks
                .get(&key)
                .filter(|t| t.artist.is_none())
                .map(|t| t.label.clone())
        });
        let Some(known_label) = known_label else {
            continue;
        };
        let mut e = DiscoverEvent::new("track", DateTimeOffset::default());
        e.track_key = Some(key);
        e.artist = Some(track.artist.clone());
        e.title = Some(track.title.clone());
        e.release_title = Some(release.title.clone());
        e.release_date = release.date;
        e.label = release.label.clone().or(known_label);
        discover_store::append(e);
    }
}

/// Reads the release page of a track known only by URL, on Toni's click.
/// `Some(words)` when it did not work out.
pub async fn look_up(track_key: &str) -> Option<String> {
    let url = with_state(|s| {
        s.tracks
            .get(track_key)
            .and_then(|t| t.release_url.clone().or_else(|| t.track_url.clone()))
    });
    let Some(url) = url else {
        return Some("No URL to look up".to_owned());
    };
    match discover_api::get_release(&url).await {
        Ok(release) => {
            let info = to_info(&release, "");
            resolve_url_tracks(&info);
            changed();
            let resolved =
                with_state(|s| s.tracks.get(track_key).is_some_and(|t| t.artist.is_some()));
            (!resolved).then(|| "That track is not on the release page".to_owned())
        }
        Err(e) => Some(e.message),
    }
}

/// Stars from Traktor's ranking: 51 per star.
#[must_use]
pub fn stars(ranking: Option<i32>) -> i32 {
    ranking.map_or(0, |r| ((f64::from(r) / 51.0).round() as i32).clamp(0, 5))
}

fn build_from_collection(c: &Collection) {
    let all_tracks = &c.tracks;
    // Which genre folders' playlists hold each track, and how often.
    let mut genre_counts: HashMap<String, IndexMap<String, usize>> = HashMap::new();
    let mut playlist_paths: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut playlists: IndexMap<String, (String, String)> = IndexMap::new();
    for folder in c
        .folders
        .iter()
        .filter(|f| genres::is_genre(f.name.as_deref()))
    {
        let genre = folder.name.clone().unwrap_or_default();
        for playlist in &folder.playlists {
            playlists.insert(
                playlist.uuid.clone(),
                (playlist.name.clone(), genre.clone()),
            );
            let paths: Vec<String> = playlist
                .tracks
                .iter()
                .filter_map(|&i| all_tracks.get(i))
                .map(|t| t.path.clone())
                .collect();
            for path in &paths {
                *genre_counts
                    .entry(path.clone())
                    .or_default()
                    .entry(genre.clone())
                    .or_insert(0) += 1;
            }
            playlist_paths.insert(playlist.uuid.clone(), paths);
        }
    }

    let order = |g: &str| {
        genres::ALL
            .iter()
            .position(|x| *x == g)
            .unwrap_or(usize::MAX)
    };
    let mut by_path: IndexMap<String, CollectionTrack> = IndexMap::new();
    for t in c.collection_tracks() {
        let genres: Vec<String> = genre_counts.get(&t.path).map_or_else(Vec::new, |counts| {
            let mut list: Vec<(&String, &usize)> = counts.iter().collect();
            list.sort_by(|a, b| b.1.cmp(a.1).then(order(a.0).cmp(&order(b.0))));
            list.into_iter().map(|(g, _)| g.clone()).collect()
        });
        by_path.insert(
            t.path.clone(),
            CollectionTrack {
                artist: t.artist.clone().unwrap_or_default(),
                title: t.title.clone().unwrap_or_default(),
                label: t.label.clone(),
                stars: stars(c.ranking_of(Some(t))),
                plays: c.play_count_of(Some(t)),
                imported: track_date::parse(t.import_date.as_deref()),
                last_played: track_date::parse(c.last_played_of(Some(t))),
                comment: t.comment.clone(),
                genres,
            },
        );
    }
    let by_playlist: HashMap<String, Vec<CollectionTrack>> = playlist_paths
        .iter()
        .map(|(uuid, paths)| {
            (
                uuid.clone(),
                paths
                    .iter()
                    .filter_map(|p| by_path.get(p).cloned())
                    .collect(),
            )
        })
        .collect();
    let owned = OwnedIndex::new(c.collection_tracks().iter().map(|t| {
        (
            t.artist.as_deref().unwrap_or(""),
            t.title.as_deref().unwrap_or(""),
        )
    }));
    let known_urls = known_bandcamp_urls(c);
    let tracks: Vec<CollectionTrack> = by_path.into_values().collect();
    with(|s| {
        s.tracks = Rc::new(tracks);
        s.by_playlist = by_playlist;
        s.playlists = playlists;
        s.owned = Rc::new(owned);
        s.known_urls = known_urls;
    });
}

/// Bandcamp writes "Visit https://<seller>.bandcamp.com" into its downloads'
/// comments: exact URLs for their labels and artists.
fn known_bandcamp_urls(c: &Collection) -> HashMap<String, String> {
    let mut urls = HashMap::new();
    let Ok(re) = regex::Regex::new(r"(?i)https?://([a-z0-9-]+)\.bandcamp\.com") else {
        return urls;
    };
    for t in c.collection_tracks() {
        let Some(caps) = t.comment.as_deref().and_then(|c| re.captures(c)) else {
            continue;
        };
        let Some(seller) = caps.get(1) else {
            continue;
        };
        let url = format!("https://{}.bandcamp.com", seller.as_str().to_lowercase());
        if let Some(label) = t.label.as_deref().filter(|l| !l.trim().is_empty()) {
            urls.entry(format!("label:{}", names::entity_key(Some(label))))
                .or_insert_with(|| url.clone());
        }
        for a in names::split_artists(t.artist.as_deref()) {
            urls.entry(format!("artist:{}", names::entity_key(Some(&a))))
                .or_insert_with(|| url.clone());
        }
    }
    urls
}

#[must_use]
pub fn known_url_for(kind: SeedKind, name: &str) -> Option<String> {
    let key = format!(
        "{}:{}",
        if kind == SeedKind::Label {
            "label"
        } else {
            "artist"
        },
        names::entity_key(Some(name))
    );
    with(|s| s.known_urls.get(&key).cloned())
}

#[must_use]
pub fn owned() -> Rc<OwnedIndex> {
    with(|s| Rc::clone(&s.owned))
}

/* ---------- seeds ---------- */

fn filter(list: Vec<SeedCandidate>) -> Vec<SeedCandidate> {
    with_state(|state| {
        list.into_iter()
            .filter(|c| !state.stop_names.contains(&names::normalize(Some(&c.name))))
            .collect()
    })
}

#[must_use]
pub fn eti_lisaa_candidates() -> Vec<SeedCandidate> {
    let tracks = with(|s| Rc::clone(&s.tracks));
    filter(seed_finder::eti_lisaa(&tracks))
}

/// A genre's playlists, by name.
#[must_use]
pub fn playlists_of(genre: &str) -> Vec<(String, String)> {
    let mut list: Vec<(String, String)> = with(|s| {
        s.playlists
            .iter()
            .filter(|(_, (_, g))| g == genre)
            .map(|(uuid, (name, _))| (uuid.clone(), name.clone()))
            .collect()
    });
    list.sort_by(|a, b| cmp_ignore_case(&a.1, &b.1));
    list
}

#[must_use]
pub fn playlist_candidates(uuid: &str, min_stars: i32) -> Vec<SeedCandidate> {
    let found = with(|s| {
        let (name, genre) = s.playlists.get(uuid)?.clone();
        let tracks = s.by_playlist.get(uuid)?.clone();
        Some((name, genre, tracks))
    });
    let Some((name, genre, tracks)) = found else {
        return Vec::new();
    };
    filter(seed_finder::from_playlist(
        &tracks,
        &genre,
        &name,
        PlaylistSeeds {
            min_stars,
            artists: true,
            labels: true,
        },
    ))
}

fn today() -> NaiveDate {
    discover_store::now().0.with_timezone(&Utc).date_naive()
}

#[must_use]
pub fn top_candidates(genre: &str, kind: SeedKind) -> Vec<SeedCandidate> {
    let tracks = with(|s| Rc::clone(&s.tracks));
    filter(seed_finder::top_list(&tracks, genre, kind, today(), 30))
}

#[must_use]
pub fn seeds_of(genre: &str) -> Vec<Seed> {
    let mut seeds: Vec<Seed> = with_state(|s| {
        s.seeds
            .values()
            .filter(|x| x.genre == genre)
            .cloned()
            .collect()
    });
    seeds.sort_by(|a, b| {
        a.origin
            .cmp(&b.origin)
            .then(a.kind.cmp(&b.kind))
            .then_with(|| cmp_ignore_case(&a.name, &b.name))
    });
    seeds
}

#[must_use]
pub fn seed(key: &str) -> Option<Seed> {
    with_state(|s| s.seeds.get(key).cloned())
}

#[must_use]
pub fn is_watched(key: &str) -> bool {
    with_state(|s| s.seeds.contains_key(key))
}

pub fn add_seed(c: &SeedCandidate, url: Option<String>) {
    let mut e = DiscoverEvent::new("seed-add", DateTimeOffset::default());
    e.seed_key = Some(c.key());
    e.kind = Some(c.kind);
    e.name = Some(c.name.clone());
    e.genre = Some(c.genre.clone());
    e.origin = Some(c.origin);
    e.reason = Some(c.reason.clone());
    e.url = url.or_else(|| known_url_for(c.kind, &c.name));
    discover_store::append(e);
}

#[must_use]
pub fn manual_candidate(kind: SeedKind, name: &str, genre: &str) -> SeedCandidate {
    SeedCandidate {
        kind,
        name: name.trim().to_owned(),
        genre: genre.to_owned(),
        origin: SeedOrigin::Manual,
        tracks: 0,
        rated4: 0,
        plays: 0,
        last_activity: None,
        score: 0.0,
        reason: "Added by hand".to_owned(),
    }
}

pub fn remove_seed(key: &str) {
    let mut e = DiscoverEvent::new("seed-remove", DateTimeOffset::default());
    e.seed_key = Some(key.to_owned());
    discover_store::append(e);
}

pub fn never_suggest(name: &str) {
    let mut e = DiscoverEvent::new("stop-name", DateTimeOffset::default());
    e.name = Some(name.to_owned());
    discover_store::append(e);
}

pub fn set_seed_url(key: &str, url: Option<&str>) {
    let mut e = DiscoverEvent::new("seed-url", DateTimeOffset::default());
    e.seed_key = Some(key.to_owned());
    e.url = url.map(|u| u.trim().to_owned());
    discover_store::append(e);
}

/// Toni editing the watermark by hand: may lower or clear it.
pub fn set_watermark(key: &str, month: Option<String>) {
    let mut e = DiscoverEvent::new("watermark", DateTimeOffset::default());
    e.seed_key = Some(key.to_owned());
    e.month = month;
    e.clear = Some(true);
    discover_store::append(e);
}

/// "Heard through" from the queue: only ever raises it.
pub fn raise_watermark(key: &str, month: &str) {
    let mut e = DiscoverEvent::new("watermark", DateTimeOffset::default());
    e.seed_key = Some(key.to_owned());
    e.month = Some(month.to_owned());
    discover_store::append(e);
}

/// Offered only when this session has read the seed's whole list down to its
/// watermark: the walk goes newest first, so anything unread is older, and a
/// watermark above it would hide it unheard.
#[must_use]
pub fn heard_through_offer(seed: &Seed) -> Option<String> {
    let p = progress_of(&seed.key);
    if p.refs.is_empty() || p.walked < p.refs.len() {
        return None;
    }
    let (releases, owned) = with(|s| (all_releases(s), Rc::clone(&s.owned)));
    with_state(|state| queue::heard_through(state, seed, &releases, &owned))
}

/* ---------- releases ---------- */

fn all_releases(s: &Service) -> Vec<ReleaseInfo> {
    s.releases.values().cloned().collect()
}

/// The seed's progress this session; a blank one when it has none.
#[must_use]
pub fn progress_of(key: &str) -> SeedProgress {
    with(|s| s.progress.get(key).cloned().unwrap_or_default())
}

fn with_progress<R>(key: &str, f: impl FnOnce(&mut SeedProgress) -> R) -> R {
    with(|s| f(s.progress.entry(key.to_owned()).or_default()))
}

#[must_use]
pub fn release_count(key: &str) -> usize {
    with(|s| s.releases.values().filter(|r| r.seed_key == key).count())
}

#[must_use]
pub fn has_more(key: &str) -> bool {
    let p = progress_of(key);
    !p.refs.is_empty() && p.walked < p.refs.len()
}

fn say(key: &str, message: String) {
    with(|s| {
        s.progress.entry(key.to_owned()).or_default().message = Some(message.clone());
        if let Some(run) = active_run(s) {
            run.detail = Some(message);
        }
    });
    changed();
}

fn active_run(s: &mut Service) -> Option<&mut RefreshRun> {
    let genre = s.active.clone()?;
    s.runs.get_mut(&genre)
}

fn count_request() {
    with(|s| {
        if let Some(run) = active_run(s) {
            run.requests += 1;
        }
    });
    changed();
}

/// Fetches a seed's release list, then walks it newest first, fetching release
/// pages until one is at or before the watermark, or `step` new pages were
/// read (spike S1: the list has no dates). One request at a time; the server
/// spaces them 2 s apart.
pub async fn refresh_seed(key: &str, force: bool, step: usize) {
    let Some(seed) = seed(key) else {
        return;
    };
    if progress_of(key).busy {
        return;
    }
    let url = seed.bandcamp_url.clone().filter(|u| !u.trim().is_empty());
    let Some(url) = url else {
        with_progress(key, |p| {
            p.error_status = None;
            p.error = (!seed.not_on_bandcamp).then(|| NO_URL_MESSAGE.to_owned());
        });
        changed();
        return;
    };

    with(|s| {
        let p = s.progress.entry(key.to_owned()).or_default();
        p.error = None;
        p.error_status = None;
        p.busy = true;
        p.fetched_this_step = 0;
        p.stopped_at_watermark = false;
        if let Some(run) = active_run(s) {
            run.current_seed = Some(key.to_owned());
        }
    });
    say(
        key,
        format!("Checking {}… reading the release list", seed.name),
    );
    let result = walk(&seed, &url, force, step).await;
    if let Err(e) = result {
        with_progress(key, |p| {
            p.error = Some(if e.status == 404 {
                format!("no Bandcamp page at {} (404)", host_of(&url))
            } else {
                e.message.clone()
            });
            p.error_status = Some(e.status);
        });
    }
    with_progress(key, |p| p.busy = false);
    changed();
}

async fn walk(
    seed: &Seed,
    url: &str,
    force: bool,
    step: usize,
) -> Result<(), tgd_core::discover::api::DiscoverApiError> {
    let key = seed.key.as_str();
    if force || progress_of(key).refs.is_empty() {
        count_request();
        let list = discover_api::list_releases(url, force).await?;
        with_progress(key, |p| {
            p.listed = list.releases.len();
            p.refs = list.releases;
            p.walked = 0;
        });
    }
    let refs = progress_of(key).refs;
    if refs.is_empty() {
        with_progress(key, |p| {
            p.error = Some("no releases on that page. Is it the right Bandcamp page?".to_owned());
        });
        return Ok(());
    }

    let start = progress_of(key).walked;
    for (i, r) in refs.iter().enumerate().skip(start) {
        with_progress(key, |p| p.walked = i + 1);
        let heard =
            with_state(|s| s.is_release_heard(&r.url, Some(&r.title), None, r.artist.as_deref()));
        if heard {
            continue;
        }
        let cached = with(|s| s.releases.get(&upper(&r.url)).cloned());
        let info = match cached {
            Some(info) => info,
            None => {
                if progress_of(key).fetched_this_step >= step {
                    with_progress(key, |p| p.walked = i);
                    break;
                }
                say(
                    key,
                    format!("Checking {}… {}/{} releases", seed.name, i + 1, refs.len()),
                );
                count_request();
                let release = discover_api::get_release(&r.url).await?;
                with_progress(key, |p| p.fetched_this_step += 1);
                let info = to_info(&release, key);
                with(|s| {
                    s.releases.insert(upper(&info.url), info.clone());
                    if !info.url.eq_ignore_ascii_case(&r.url) {
                        s.releases.insert(upper(&r.url), info.clone());
                    }
                });
                resolve_url_tracks(&info);
                save_release_cache();
                changed();
                info
            }
        };
        // The grid is newest first: past the watermark, everything below is older.
        let watermark = with_state(|s| s.seeds.get(key).and_then(|x| x.watermark.clone()));
        if before_watermark(info.date, watermark.as_deref()) {
            with_progress(key, |p| {
                p.stopped_at_watermark = true;
                p.walked = refs.len();
            });
            break;
        }
    }
    with_progress(key, |p| {
        p.refreshed = true;
        p.message = Some(if p.walked < p.refs.len() {
            format!(
                "{} of {} releases read. Load older for more.",
                p.walked,
                p.refs.len()
            )
        } else {
            format!("All {} releases read.", p.refs.len())
        });
    });
    Ok(())
}

/* ---------- refresh runs ---------- */

/// The last run in a genre, running or finished in this session.
#[must_use]
pub fn run_of(genre: &str) -> Option<RefreshRun> {
    with(|s| s.runs.get(genre).cloned())
}

/// A run is going: one at a time, since the server serialises Bandcamp requests anyway.
#[must_use]
pub fn searching() -> bool {
    with(|s| s.active.is_some())
}

/// An upper bound on the requests the active run still needs, for "about N s left".
#[must_use]
pub fn requests_left(run: &RefreshRun) -> usize {
    let later = run.total.saturating_sub(run.done + 1) * MAX_REQUESTS_PER_SEED;
    let p = run
        .current_seed
        .as_deref()
        .map(progress_of)
        .filter(|p| p.busy && !p.refs.is_empty());
    let current = match p {
        Some(p) => (RELEASES_PER_STEP.saturating_sub(p.fetched_this_step))
            .min(p.refs.len().saturating_sub(p.walked)),
        None => MAX_REQUESTS_PER_SEED,
    };
    current + later
}

type Step<T> = Rc<dyn Fn(T) -> LocalBoxFuture<'static, SeedOutcome>>;

/// Runs `items` one after another as one run. `false` when another run is
/// going or there is nothing to do.
async fn run<T: Clone + 'static>(
    genre: &str,
    title: String,
    items: Vec<T>,
    name: fn(&T) -> String,
    step: Step<T>,
) -> bool {
    let started = with(|s| {
        if s.active.is_some() || items.is_empty() {
            return false;
        }
        s.runs.insert(
            genre.to_owned(),
            RefreshRun {
                genre: genre.to_owned(),
                title,
                total: items.len(),
                done: 0,
                current: None,
                detail: None,
                current_seed: None,
                requests: 0,
                running: true,
                started_at_ms: browser::epoch_ms(),
                results: Vec::new(),
            },
        );
        s.active = Some(genre.to_owned());
        true
    });
    if !started {
        return false;
    }
    changed();
    for (i, item) in items.iter().enumerate() {
        with(|s| {
            if let Some(run) = active_run(s) {
                run.current = Some(name(item));
                run.detail = None;
                run.current_seed = None;
            }
        });
        changed();
        let outcome = step(item.clone()).await;
        let cap = outcome.cap_spent;
        with(|s| {
            if let Some(run) = active_run(s) {
                run.results.push(outcome);
                run.done = i + 1;
                if cap {
                    for rest in items.iter().skip(i + 1) {
                        run.results.push(SeedOutcome {
                            name: name(rest),
                            kind: OutcomeKind::Error,
                            text: "not checked: today's Bandcamp request cap is spent".to_owned(),
                            cap_spent: true,
                        });
                    }
                    run.done = run.total;
                }
            }
        });
        if cap {
            break;
        }
    }
    with(|s| {
        if let Some(run) = active_run(s) {
            run.running = false;
            run.current = None;
            run.detail = None;
            run.current_seed = None;
        }
        s.active = None;
    });
    changed();
    true
}

fn seed_name(s: &Seed) -> String {
    s.name.clone()
}

fn candidate_name(c: &SeedCandidate) -> String {
    c.name.clone()
}

/// "Refresh seeds": every seed of the genre, "eti lisää" first, with a result
/// for each, including the ones it cannot search.
pub fn refresh_genre(genre: &str) {
    let seeds = seeds_of(genre);
    let genre = genre.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        let title = format!("Checking {}", plural(seeds.len(), "watched seed"));
        run(
            &genre,
            title,
            seeds,
            seed_name,
            Rc::new(|s: Seed| {
                Box::pin(async move {
                    refresh_seed(&s.key, false, RELEASES_PER_STEP).await;
                    outcome_for(&s.key)
                })
            }),
        )
        .await;
    });
}

/// One seed's Refresh or Load older, from its row.
pub fn refresh_one(key: &str, force: bool) {
    let Some(seed) = seed(key) else {
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        let genre = seed.genre.clone();
        let title = format!("Checking {}", seed.name);
        run(
            &genre,
            title,
            vec![seed],
            seed_name,
            Rc::new(move |s: Seed| {
                Box::pin(async move {
                    refresh_seed(&s.key, force, RELEASES_PER_STEP).await;
                    outcome_for(&s.key)
                })
            }),
        )
        .await;
    });
}

/// What a seed's last refresh came to, in words.
#[must_use]
pub fn outcome_for(key: &str) -> SeedOutcome {
    let Some(seed) = seed(key) else {
        return SeedOutcome::new(key, OutcomeKind::Error, "no longer watched".to_owned());
    };
    let p = progress_of(key);
    if seed.not_on_bandcamp {
        return SeedOutcome::new(
            &seed.name,
            OutcomeKind::NotOnBandcamp,
            format!(
                "marked “not on Bandcamp”, so it is skipped{}",
                via_text(&seed)
            ),
        );
    }
    if let Some(error) = &p.error {
        return SeedOutcome {
            cap_spent: p.error_status == Some(429),
            ..SeedOutcome::new(&seed.name, OutcomeKind::Error, error.clone())
        };
    }
    // By the releases this seed's walk read, not by which seed fetched them
    // first: a label and an artist on the same page share releases.
    let read: HashSet<String> = with(|s| {
        p.refs
            .iter()
            .take(p.walked)
            .map(|r| {
                upper(
                    &s.releases
                        .get(&upper(&r.url))
                        .map_or_else(|| r.url.clone(), |i| i.url.clone()),
                )
            })
            .collect()
    });
    let queued: Vec<QueueItem> = queue_of(&seed.genre)
        .into_iter()
        .filter(|q| read.contains(&upper(&q.release.url)) || q.release.seed_key == seed.key)
        .collect();
    if !queued.is_empty() {
        let releases: HashSet<String> = queued.iter().map(|q| upper(&q.release.url)).collect();
        return SeedOutcome::new(
            &seed.name,
            OutcomeKind::Queued,
            format!(
                "{} queued ({})",
                plural(releases.len(), "new release"),
                plural(queued.len(), "track")
            ),
        );
    }
    let more = if has_more(key) {
        format!(
            " Read {} of {} releases; “Load older” under Seeds reads further back.",
            p.walked, p.listed
        )
    } else {
        String::new()
    };
    match &seed.watermark {
        Some(w) => SeedOutcome::new(
            &seed.name,
            OutcomeKind::NothingNew,
            format!("no new releases since {w}.{more}"),
        ),
        None => SeedOutcome::new(
            &seed.name,
            OutcomeKind::NothingNew,
            format!(
                "nothing new: every release read is heard or already in your collection.{more}"
            ),
        ),
    }
}

/// Adds a suggestion and searches it at once. Its Bandcamp page is checked
/// first: a seed whose page does not exist is not added. With no URL given,
/// the collection's "Visit …bandcamp.com" comment is used, else the name is
/// guessed as <slug>.bandcamp.com. `on_done` gets the outcome.
pub fn add_and_search(
    candidate: SeedCandidate,
    url: Option<String>,
    on_done: impl FnOnce(SeedOutcome) + 'static,
) {
    wasm_bindgen_futures::spawn_local(async move {
        let result: Rc<RefCell<Option<SeedOutcome>>> = Rc::new(RefCell::new(None));
        let slot = Rc::clone(&result);
        let genre = candidate.genre.clone();
        let title = format!("Adding {}", candidate.name);
        let name = candidate.name.clone();
        run(
            &genre,
            title,
            vec![candidate],
            candidate_name,
            Rc::new(move |c: SeedCandidate| {
                let url = url.clone();
                let slot = Rc::clone(&slot);
                Box::pin(async move {
                    let outcome = add_one(c, url).await;
                    *slot.borrow_mut() = Some(outcome.clone());
                    outcome
                })
            }),
        )
        .await;
        let outcome = result.borrow_mut().take().unwrap_or_else(|| {
            SeedOutcome::new(
                &name,
                OutcomeKind::NotAdded,
                "another search is still running; try again when it is done".to_owned(),
            )
        });
        on_done(outcome);
    });
}

/// "Add all N", after the cost warning: one after another, each checked before it is added.
pub fn add_all_and_search(genre: &str, candidates: Vec<SeedCandidate>) {
    let genre = genre.to_owned();
    wasm_bindgen_futures::spawn_local(async move {
        let title = format!("Adding {}", plural(candidates.len(), "seed"));
        run(
            &genre,
            title,
            candidates,
            candidate_name,
            Rc::new(|c: SeedCandidate| Box::pin(add_one(c, None))),
        )
        .await;
    });
}

/// "Try <slug>.bandcamp.com" on a watched seed with no URL: kept only if that page exists.
pub fn guess_seed_url(key: &str) {
    let Some(seed) = seed(key) else {
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        let genre = seed.genre.clone();
        let title = format!("Looking for {} on Bandcamp", seed.name);
        run(
            &genre,
            title,
            vec![seed],
            seed_name,
            Rc::new(|s: Seed| {
                Box::pin(async move {
                    let url = guess_url(&s.name);
                    let check = check_page(&s.name, &url).await;
                    match check {
                        Err((error, cap)) => {
                            let text = format!("{error}{}", via_text(&s));
                            with_progress(&s.key, |p| {
                                p.error = Some(text.clone());
                                p.error_status = Some(if cap { 429 } else { 404 });
                            });
                            changed();
                            SeedOutcome {
                                cap_spent: cap,
                                ..SeedOutcome::new(&s.name, OutcomeKind::Error, text)
                            }
                        }
                        Ok(refs) => {
                            set_seed_url(&s.key, Some(&url));
                            use_list(&s.key, refs);
                            refresh_seed(&s.key, false, RELEASES_PER_STEP).await;
                            outcome_for(&s.key)
                        }
                    }
                })
            }),
        )
        .await;
    });
}

/// Toni says the seed has no Bandcamp page: Refresh skips it and says so.
pub fn mark_not_on_bandcamp(key: &str) {
    with_progress(key, |p| p.error = None);
    let mut e = DiscoverEvent::new("seed-url", DateTimeOffset::default());
    e.seed_key = Some(key.to_owned());
    e.not_on_bandcamp = Some(true);
    discover_store::append(e);
}

/// Labels Toni already watches in the seed's genre that carry this artist's
/// tracks in the collection: watching the label finds them without a
/// Bandcamp page of the artist's own.
#[must_use]
pub fn watched_labels_of(kind: SeedKind, name: &str, genre: &str) -> Vec<String> {
    if kind != SeedKind::Artist {
        return Vec::new();
    }
    let key = names::entity_key(Some(name));
    let tracks = with(|s| Rc::clone(&s.tracks));
    let mut labels: Vec<String> = Vec::new();
    for t in tracks.iter() {
        let Some(label) = &t.label else {
            continue;
        };
        if !t.genres.iter().any(|g| g == genre)
            || !names::split_artists(Some(&t.artist))
                .iter()
                .any(|a| names::entity_key(Some(a)) == key)
        {
            continue;
        }
        if !labels.iter().any(|l| l.eq_ignore_ascii_case(label)) {
            labels.push(label.clone());
        }
    }
    with_state(|s| {
        labels
            .into_iter()
            .filter(|l| s.seeds.contains_key(&seed_key(SeedKind::Label, l, genre)))
            .collect()
    })
}

fn via_text(seed: &Seed) -> String {
    let labels = watched_labels_of(seed.kind, &seed.name, &seed.genre);
    if labels.is_empty() {
        String::new()
    } else {
        format!(
            " (its releases appear via {}, which you watch)",
            labels.join(", ")
        )
    }
}

#[must_use]
pub fn guess_url(name: &str) -> String {
    format!("https://{}.bandcamp.com", names::bandcamp_slug_guess(name))
}

/// `new Uri(url).Host`, or the text itself when it is not an absolute URL.
#[must_use]
pub fn host_of(url: &str) -> String {
    let Some((scheme, rest)) = url.trim().split_once("://") else {
        return url.to_owned();
    };
    if scheme.is_empty()
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    {
        return url.to_owned();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = host.split(':').next().unwrap_or("");
    if host.is_empty() {
        url.to_owned()
    } else {
        host.to_lowercase()
    }
}

/// Suggestions for an empty Listen tab: "eti lisää" first, then the genre's
/// top lists, ones with a known Bandcamp page first.
#[must_use]
pub fn suggestions(genre: &str, count: usize) -> Vec<SeedCandidate> {
    let eti: Vec<SeedCandidate> = eti_lisaa_candidates()
        .into_iter()
        .filter(|c| c.genre == genre)
        .collect();
    let mut top: Vec<SeedCandidate> = top_candidates(genre, SeedKind::Label)
        .into_iter()
        .take(10)
        .chain(top_candidates(genre, SeedKind::Artist).into_iter().take(10))
        .collect();
    top.sort_by(|a, b| {
        known_url_for(a.kind, &a.name)
            .is_none()
            .cmp(&known_url_for(b.kind, &b.name).is_none())
            .then(b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal))
    });
    let mut seen = HashSet::new();
    eti.into_iter()
        .chain(top)
        .filter(|c| !is_watched(&c.key()))
        .filter(|c| seen.insert(c.key()))
        .take(count)
        .collect()
}

/// Requests used today and the daily cap, from the server; the default cap when it cannot say.
pub async fn usage() -> (Option<i32>, i32) {
    match discover_api::status().await {
        Ok(s) => (Some(s.bandcamp.used_today), s.bandcamp.daily_cap),
        Err(_) => (None, DEFAULT_DAILY_CAP),
    }
}

async fn add_one(c: SeedCandidate, url: Option<String>) -> SeedOutcome {
    let url = match url.filter(|u| !u.trim().is_empty()) {
        Some(u) => u.trim().to_owned(),
        None => known_url_for(c.kind, &c.name).unwrap_or_else(|| guess_url(&c.name)),
    };
    let refs = match check_page(&c.name, &url).await {
        Ok(refs) => refs,
        Err((error, cap)) => {
            let labels = watched_labels_of(c.kind, &c.name, &c.genre);
            let via = if labels.is_empty() {
                String::new()
            } else {
                format!(
                    " Its releases already appear via {}, which you watch.",
                    labels.join(", ")
                )
            };
            return SeedOutcome {
                cap_spent: cap,
                ..SeedOutcome::new(
                    &c.name,
                    OutcomeKind::NotAdded,
                    format!("not added: {error}.{via}"),
                )
            };
        }
    };
    add_seed(&c, Some(url.clone()));
    let key = c.key();
    let current = seed(&key).and_then(|s| s.bandcamp_url);
    if !current.is_some_and(|u| u.eq_ignore_ascii_case(&url)) {
        // Already watched (another device, or re-added): use the page just checked.
        set_seed_url(&key, Some(&url));
    }
    use_list(&key, refs);
    refresh_seed(&key, false, RELEASES_PER_STEP).await;
    outcome_for(&key)
}

fn use_list(key: &str, refs: Vec<ReleaseRef>) {
    with_progress(key, |p| {
        p.listed = refs.len();
        p.refs = refs;
        p.walked = 0;
    });
}

/// Reads a Bandcamp page's release list, which both checks the page exists
/// and starts the walk. `Err((words, cap spent))`.
async fn check_page(name: &str, url: &str) -> Result<Vec<ReleaseRef>, (String, bool)> {
    let host = host_of(url);
    with(|s| {
        if let Some(run) = active_run(s) {
            run.detail = Some(format!("Checking {name}… looking for {host}"));
        }
    });
    changed();
    count_request();
    match discover_api::list_releases(url, false).await {
        Ok(list) if list.releases.is_empty() => Err((
            format!("no releases at {host}. Is it the right Bandcamp page?"),
            false,
        )),
        Ok(list) => Ok(list.releases),
        Err(e) if e.status == 404 => Err((format!("no Bandcamp page at {host}"), false)),
        Err(e) => Err((e.message, e.status == 429)),
    }
}

fn to_info(r: &Release, seed_key: &str) -> ReleaseInfo {
    ReleaseInfo {
        source: r.source.clone(),
        url: match (&r.album_url, r.r#type.as_str()) {
            (Some(album), "track") => album.clone(),
            _ => r.url.clone(),
        },
        title: r.title.clone(),
        artist: r.artist.clone(),
        label: r.label.clone(),
        date: r.release_date.map(|d| d.0.with_timezone(&Utc).date_naive()),
        tags: r.tags.clone(),
        tracks: r
            .tracks
            .iter()
            .map(|t| ReleaseTrack {
                track_id: t.track_id,
                number: t.number,
                title: t.title.clone(),
                artist: t.artist.clone(),
                duration: t.duration,
                track_url: t.track_url.clone(),
                playable: t.playable,
            })
            .collect(),
        seed_key: seed_key.to_owned(),
    }
}

/// The Listen queue of a genre.
#[must_use]
pub fn queue_of(genre: &str) -> Vec<QueueItem> {
    let (releases, owned) = with(|s| (all_releases(s), Rc::clone(&s.owned)));
    with_state(|state| queue::build(state, genre, &releases, &owned))
}

/* ---------- triage ---------- */

fn track_event(item: &QueueItem) -> DiscoverEvent {
    let mut e = DiscoverEvent::new("track", DateTimeOffset::default());
    e.track_key = Some(item.track_key.clone());
    e.release_url = Some(item.release.url.clone());
    e.artist = Some(item.track.artist.clone());
    e.title = Some(item.track.title.clone());
    e.label = item.release.label.clone();
    e.release_title = Some(item.release.title.clone());
    e.release_date = item.release.date;
    e.genre = with_state(|s| s.seeds.get(&item.release.seed_key).map(|x| x.genre.clone()));
    e.url = item.track.track_url.clone();
    e
}

/// A verdict, rating, buy decision or note on a queue item.
pub fn judge_item(
    item: &QueueItem,
    pass1: Option<Pass1>,
    rating: Option<i32>,
    decision: Option<Decision>,
    note: Option<String>,
) {
    let mut e = track_event(item);
    e.pass1 = pass1;
    e.rating = rating;
    e.decision = decision;
    e.note = note;
    discover_store::append(e);
}

/// A rating, decision, note or "bought" on a track already judged.
pub fn judge_track(
    key: &str,
    rating: Option<i32>,
    decision: Option<Decision>,
    note: Option<String>,
    bought: Option<bool>,
) {
    let mut e = DiscoverEvent::new("track", DateTimeOffset::default());
    e.track_key = Some(key.to_owned());
    e.rating = rating;
    e.decision = decision;
    e.note = note;
    e.bought = bought;
    discover_store::append(e);
}

/// The undo of a mis-tap: the verdict goes, "heard" stays (ADR §4.3), so it
/// does not come back to the queue.
pub fn clear_verdict(key: &str) {
    let mut e = DiscoverEvent::new("track", DateTimeOffset::default());
    e.track_key = Some(key.to_owned());
    e.clear = Some(true);
    discover_store::append(e);
}

/// Skips every queued track of a release, and marks the release heard.
pub fn skip_release(item: &QueueItem, queue: &[QueueItem]) {
    for other in queue.iter().filter(|q| q.release.url == item.release.url) {
        let mut e = track_event(other);
        e.pass1 = Some(Pass1::Skip);
        discover_store::append(e);
    }
    let mut e = DiscoverEvent::new("release-heard", DateTimeOffset::default());
    e.release_url = Some(item.release.url.clone());
    discover_store::append(e);
}

#[must_use]
pub fn track(key: &str) -> Option<TrackState> {
    with_state(|s| s.tracks.get(key).cloned())
}

#[must_use]
pub fn is_judged(key: &str) -> bool {
    with_state(|s| s.tracks.contains_key(key))
}

/* ---------- shortlist ---------- */

fn pass1_order(p: Option<Pass1>) -> u8 {
    match p {
        None => 0,
        Some(Pass1::Skip) => 1,
        Some(Pass1::Maybe) => 2,
        Some(Pass1::Like) => 3,
    }
}

#[must_use]
pub fn shortlist(genre: &str) -> Vec<TrackState> {
    let mut list: Vec<TrackState> = with_state(|s| {
        s.tracks
            .values()
            .filter(|t| {
                t.genre.as_deref() == Some(genre) && t.decision == Some(Decision::Buy) && !t.bought
            })
            .cloned()
            .collect()
    });
    list.sort_by(|a, b| {
        b.rating
            .unwrap_or(0)
            .cmp(&a.rating.unwrap_or(0))
            .then(a.release_date.cmp(&b.release_date))
            .then_with(|| {
                cmp_ignore_case(
                    a.artist.as_deref().unwrap_or(""),
                    b.artist.as_deref().unwrap_or(""),
                )
            })
    });
    list
}

#[must_use]
pub fn liked(genre: &str) -> Vec<TrackState> {
    let mut list: Vec<TrackState> = with_state(|s| {
        s.tracks
            .values()
            .filter(|t| {
                t.genre.as_deref() == Some(genre)
                    && matches!(t.pass1, Some(Pass1::Like | Pass1::Maybe))
                    && t.decision.is_none()
            })
            .cloned()
            .collect()
    });
    list.sort_by(|a, b| {
        pass1_order(a.pass1)
            .cmp(&pass1_order(b.pass1))
            .then(b.rating.unwrap_or(0).cmp(&a.rating.unwrap_or(0)))
            .then(a.release_date.cmp(&b.release_date))
    });
    list
}

/* ---------- release cache ---------- */

fn load_release_cache() {
    let Some(json) = browser::local_get(RELEASE_CACHE_KEY).filter(|j| !j.is_empty()) else {
        return;
    };
    // A broken cache only costs refetches.
    let Ok(list) = serde_json::from_str::<Vec<ReleaseInfo>>(&json) else {
        return;
    };
    with(|s| {
        s.releases = list.into_iter().map(|r| (upper(&r.url), r)).collect();
    });
}

fn save_release_cache() {
    let list = with(|s| distinct_releases(&s.releases));
    if let Ok(json) = serde_json::to_string(&list) {
        browser::local_set(RELEASE_CACHE_KEY, &json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_and_plurals() {
        assert_eq!(
            host_of("https://CarnivorRecords.bandcamp.com/music"),
            "carnivorrecords.bandcamp.com"
        );
        assert_eq!(host_of("not a url"), "not a url");
        assert_eq!(plural(1, "seed"), "1 seed");
        assert_eq!(plural(2, "seed"), "2 seeds");
        assert_eq!(stars(Some(204)), 4);
        assert_eq!(stars(Some(255)), 5);
        assert_eq!(stars(None), 0);
    }
}
