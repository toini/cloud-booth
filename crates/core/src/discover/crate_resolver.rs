//! Finds a playable source for a crate item (ADR 20261025-54, "Crates"), in this
//! order: Discogs by artist and title (release, label, date and any Bandcamp page
//! it lists); Bandcamp by URL only, from Discogs or a checked guess of the
//! artist's or uploader's subdomain, never Bandcamp's search; else not found.
//! Discogs is a silent index here: the UI names only Bandcamp and Beatport.
//! SoundCloud is a separate, on-demand step (`sound_cloud`), and so is a URL Toni pastes.
//!
//! The C# methods take a `CancellationToken`; here the caller cancels by dropping the future.

use std::collections::HashSet;
use std::future::Future;

use super::api::{
    ApiTrack, DiscogsLookup, DiscogsMatch, DiscoverApiError, Release, ReleasesResponse,
    SoundCloudTrack,
};
use super::crates::{
    CrateCandidate, CrateItem, CrateResolution, CrateStatus, bandcamp_guesses, is_beatport_url,
    release_worth_opening, title_score,
};
use super::state::track_url_key;
use crate::text::{contains_ignore_case, upper_invariant};
use crate::time::format_iso_date;

/// What the resolver may ask. The app answers through the server; tests with recorded answers.
pub trait CrateLookup {
    fn discogs(
        &self,
        artist: &str,
        title: &str,
        release_id: Option<i64>,
    ) -> impl Future<Output = Result<DiscogsLookup, DiscoverApiError>>;
    fn bandcamp_list(
        &self,
        page_url: &str,
    ) -> impl Future<Output = Result<ReleasesResponse, DiscoverApiError>>;
    fn bandcamp_release(
        &self,
        release_url: &str,
    ) -> impl Future<Output = Result<Release, DiscoverApiError>>;
    fn sound_cloud(
        &self,
        url: Option<&str>,
        artist: &str,
        title: &str,
        uploader: Option<&str>,
    ) -> impl Future<Output = Result<Option<SoundCloudTrack>, DiscoverApiError>>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CrateError {
    #[error(transparent)]
    Api(#[from] DiscoverApiError),
    /// A store's limit is spent: "Find all" stops rather than marking the rest not found.
    #[error("{0}")]
    Limit(String),
}

/// Release pages read per Bandcamp page tried; each is a request.
pub const MAX_RELEASES_PER_PAGE: usize = 3;
/// Bandcamp pages tried per item: Discogs' links first, then guesses.
pub const MAX_PAGES: usize = 4;

pub struct CrateResolver<'a, L: CrateLookup> {
    lookup: &'a L,
}

impl<'a, L: CrateLookup> CrateResolver<'a, L> {
    pub fn new(lookup: &'a L) -> Self {
        Self { lookup }
    }

    /// # Errors
    /// `Limit` when a store's daily limit is spent; `Api` for a failed request that is not a wrong guess.
    pub async fn resolve(
        &self,
        item: &CrateItem,
        progress: &mut dyn FnMut(&str),
        discogs_release: Option<i64>,
    ) -> Result<CrateResolution, CrateError> {
        let mut discogs_error: Option<String> = None;
        progress("Searching Discogs…");
        let discogs = match self
            .lookup
            .discogs(&item.artist, &item.title, discogs_release)
            .await
        {
            Ok(d) => Some(d),
            Err(e) if e.status == 429 => return Err(CrateError::Limit(e.message)),
            Err(e) => {
                discogs_error = Some(e.message);
                None
            }
        };

        let best = discogs.as_ref().and_then(|d| d.best.as_ref());
        let mut pages: Vec<(String, &str)> = Vec::new();
        for u in best.map(|b| b.bandcamp_urls.as_slice()).unwrap_or_default() {
            pages.push((u.clone(), "discogs"));
        }
        // The artist's or uploader's own subdomain: a guess, checked by finding the track on it.
        for g in bandcamp_guesses(item, 2) {
            pages.push((g, "guess"));
        }

        let mut tried: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let distinct = pages.into_iter().filter(|(u, _)| {
            seen.insert(upper_invariant(
                &u.trim_end_matches('/').replace("/music", ""),
            ))
        });
        for (url, via) in distinct.take(MAX_PAGES) {
            tried.push(host(&url));
            if let Some(found) = self
                .bandcamp(item, &url, best.map(|b| b.title.as_str()), progress)
                .await?
            {
                return Ok(CrateResolution {
                    via: Some(via.into()),
                    discogs_url: best.and_then(|b| b.web_url.clone()),
                    discogs_title: describe(best),
                    ..found
                });
            }
        }

        if let Some(d) = discogs
            .as_ref()
            .filter(|d| d.ambiguous && d.candidates.len() > 1)
            && discogs_release.is_none()
        {
            return Ok(CrateResolution {
                status: CrateStatus::Ambiguous,
                candidates: Some(
                    d.candidates
                        .iter()
                        .take(5)
                        .map(|c| CrateCandidate {
                            kind: "discogs".into(),
                            title: c.title.clone(),
                            artist: Some(c.artist.clone()),
                            label: c.labels.first().cloned(),
                            year: c.year.clone(),
                            url: c.web_url.clone(),
                            discogs_id: Some(c.id),
                            ..CrateCandidate::default()
                        })
                        .collect(),
                ),
                message: Some("More than one artist by that name: pick the release".into()),
                ..CrateResolution::default()
            });
        }

        let tried = if tried.is_empty() {
            "none to try".to_owned()
        } else {
            tried.join(", ")
        };
        Ok(CrateResolution {
            status: CrateStatus::NotFound,
            label: best.and_then(|b| b.labels.first().cloned()),
            release_title: best.map(|b| b.title.clone()),
            released: best.and_then(|b| b.released.clone()),
            discogs_url: best.and_then(|b| b.web_url.clone()),
            discogs_title: describe(best),
            // Discogs is only an index for finding Bandcamp pages, so the words name what was tried on Bandcamp.
            message: Some(match discogs_error {
                None => format!("Not found yet. Tried {tried}."),
                Some(e) => format!("Not found yet ({e}). Tried {tried}."),
            }),
            ..CrateResolution::default()
        })
    }

    /// A Bandcamp, Beatport or (with its flag) SoundCloud URL Toni pasted, or a
    /// Bandcamp label or artist page to look through. A Beatport URL is never
    /// fetched: it is the buy link, heard on Beatport. Pasted onto a track already
    /// found on Bandcamp, it is added beside the Bandcamp link.
    ///
    /// # Errors
    /// `Api` with the words to show when the URL is not one to paste or has nothing on it.
    pub async fn from_url(
        &self,
        item: &CrateItem,
        url: &str,
        progress: &mut dyn FnMut(&str),
        sound_cloud: bool,
    ) -> Result<CrateResolution, CrateError> {
        let text = url.trim();
        if contains_ignore_case(text, "beatport.com") {
            if !is_beatport_url(Some(text)) {
                return Err(DiscoverApiError::new(
                    400,
                    "Paste a Beatport track URL: https://www.beatport.com/track/…/123",
                )
                .into());
            }
            if let Some(on_bandcamp) = item.resolution.as_ref().filter(|r| {
                r.status == CrateStatus::Found && r.source.as_deref() == Some("bandcamp")
            }) {
                return Ok(CrateResolution {
                    beatport_url: Some(text.to_owned()),
                    ..on_bandcamp.clone()
                });
            }
            return Ok(CrateResolution {
                status: CrateStatus::Found,
                source: Some("beatport".into()),
                page_url: Some(text.to_owned()),
                beatport_url: Some(text.to_owned()),
                title: Some(item.title.clone()),
                artist: Some(item.artist.clone()),
                via: Some("pasted".into()),
                ..CrateResolution::default()
            });
        }
        if sound_cloud && contains_ignore_case(text, "soundcloud.com") {
            progress("Checking SoundCloud…");
            let sc = self
                .lookup
                .sound_cloud(
                    Some(text),
                    &item.artist,
                    &item.title,
                    item.uploader.as_deref(),
                )
                .await?
                .ok_or_else(|| {
                    DiscoverApiError::new(404, "SoundCloud has no public track at that URL")
                })?;
            let r = self.prefer_bandcamp(item, &sc, "pasted", progress).await?;
            return Ok(if r.source.as_deref() == Some("bandcamp") {
                r
            } else {
                CrateResolution {
                    via: Some("pasted".into()),
                    ..r
                }
            });
        }
        if !contains_ignore_case(text, ".bandcamp.com") {
            let words = if sound_cloud {
                "Paste a Bandcamp, Beatport or SoundCloud URL"
            } else {
                "Paste a Bandcamp or Beatport URL"
            };
            return Err(DiscoverApiError::new(400, words).into());
        }

        let is_track = contains_ignore_case(text, "/track/");
        if contains_ignore_case(text, "/album/") || is_track {
            progress("Reading the Bandcamp page…");
            let release = self.lookup.bandcamp_release(text).await?;
            let tracks = &release.tracks;
            // A track page, or a one-track release: that is the track, whatever its title.
            let pick = if is_track {
                tracks
                    .iter()
                    .find(|t| same_url(t.track_url.as_deref(), text))
                    .or_else(|| {
                        if tracks.len() == 1 {
                            tracks.first()
                        } else {
                            None
                        }
                    })
            } else if tracks.len() == 1 {
                tracks.first()
            } else {
                best_track(item, tracks)
            };
            if let Some(pick) = pick {
                return Ok(found(&release, pick, Some("pasted")));
            }
            return Ok(CrateResolution {
                status: CrateStatus::Ambiguous,
                message: Some("Which track on that release?".into()),
                candidates: Some(
                    tracks
                        .iter()
                        .map(|t| CrateCandidate {
                            kind: "bandcamp".into(),
                            title: t.title.clone(),
                            artist: Some(t.artist.clone()),
                            label: release.label.clone(),
                            year: None,
                            url: Some(t.track_url.clone().unwrap_or_else(|| release.url.clone())),
                            track_id: Some(t.track_id),
                            release_url: Some(release.url.clone()),
                            ..CrateCandidate::default()
                        })
                        .collect(),
                ),
                ..CrateResolution::default()
            });
        }
        match self.bandcamp(item, text, None, progress).await? {
            Some(on_page) => Ok(CrateResolution {
                via: Some("pasted".into()),
                ..on_page
            }),
            None => Err(DiscoverApiError::new(
                404,
                "That Bandcamp page has no release with this track",
            )
            .into()),
        }
    }

    /// Toni picked a candidate of an ambiguous result.
    ///
    /// # Errors
    /// `Api` when the candidate is gone or holds nothing to pick; `Limit` as for `resolve`.
    pub async fn pick(
        &self,
        item: &CrateItem,
        candidate: &CrateCandidate,
        progress: &mut dyn FnMut(&str),
    ) -> Result<CrateResolution, CrateError> {
        if candidate.kind == "bandcamp"
            && let (Some(tid), Some(release_url)) =
                (candidate.track_id, candidate.release_url.as_deref())
        {
            let release = self.lookup.bandcamp_release(release_url).await?;
            return match release.tracks.iter().find(|t| t.track_id == tid) {
                Some(track) => Ok(found(&release, track, Some("picked"))),
                None => {
                    Err(DiscoverApiError::new(404, "That track is no longer on the release").into())
                }
            };
        }
        if let Some(id) = candidate.discogs_id {
            let r = Box::pin(self.resolve(item, progress, Some(id))).await?;
            return Ok(if r.status == CrateStatus::Found {
                CrateResolution {
                    via: Some("picked".into()),
                    ..r
                }
            } else {
                r
            });
        }
        Err(DiscoverApiError::new(400, "Nothing to pick").into())
    }

    /// On demand only: SoundCloud's oEmbed, for the uploader's and the artist's
    /// permalink under this title. When the track's description links a Bandcamp
    /// page (a buy link), that page is tried first, so the track plays in the bar.
    ///
    /// # Errors
    /// As for `resolve`.
    pub async fn sound_cloud(
        &self,
        item: &CrateItem,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Option<CrateResolution>, CrateError> {
        match self
            .lookup
            .sound_cloud(None, &item.artist, &item.title, item.uploader.as_deref())
            .await?
        {
            None => Ok(None),
            Some(sc) => Ok(Some(
                self.prefer_bandcamp(item, &sc, "oembed", progress).await?,
            )),
        }
    }

    async fn prefer_bandcamp(
        &self,
        item: &CrateItem,
        sc: &SoundCloudTrack,
        via: &str,
        progress: &mut dyn FnMut(&str),
    ) -> Result<CrateResolution, CrateError> {
        for url in sc.bandcamp_urls.iter().flatten().take(2) {
            if let Some(on_bandcamp) = self.bandcamp(item, url, None, progress).await?
                && on_bandcamp.status == CrateStatus::Found
            {
                return Ok(CrateResolution {
                    via: Some("soundcloud-link".into()),
                    message: Some(format!("Linked from its SoundCloud page: {}", sc.url)),
                    ..on_bandcamp
                });
            }
        }
        Ok(found_on_sound_cloud(sc, via))
    }

    async fn bandcamp(
        &self,
        item: &CrateItem,
        url: &str,
        discogs_release_title: Option<&str>,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Option<CrateResolution>, CrateError> {
        match self
            .bandcamp_inner(item, url, discogs_release_title, progress)
            .await
        {
            Ok(r) => Ok(r),
            Err(e) if matches!(e.status, 404 | 400 | 502) => Ok(None), // a wrong guess, a stub page
            Err(e) if e.status == 429 => Err(CrateError::Limit(e.message)),
            Err(e) => Err(CrateError::Api(e)),
        }
    }

    async fn bandcamp_inner(
        &self,
        item: &CrateItem,
        url: &str,
        discogs_release_title: Option<&str>,
        progress: &mut dyn FnMut(&str),
    ) -> Result<Option<CrateResolution>, DiscoverApiError> {
        if contains_ignore_case(url, "/album/") || contains_ignore_case(url, "/track/") {
            progress(&format!("Reading {}…", host(url)));
            let release = self.lookup.bandcamp_release(url).await?;
            return Ok(best_track(item, &release.tracks).map(|t| found(&release, t, None)));
        }

        progress(&format!("Reading {} on Bandcamp…", host(url)));
        let list = self.lookup.bandcamp_list(url).await?;
        let mut open: Vec<_> = list
            .releases
            .iter()
            .filter(|r| release_worth_opening(item, &r.title, discogs_release_title))
            .collect();
        if open.is_empty() && list.releases.len() <= MAX_RELEASES_PER_PAGE {
            open = list.releases.iter().collect();
        }
        for r in open.into_iter().take(MAX_RELEASES_PER_PAGE) {
            progress(&format!("Reading {} on {}…", r.title, host(url)));
            let release = self.lookup.bandcamp_release(&r.url).await?;
            if let Some(t) = best_track(item, &release.tracks) {
                return Ok(Some(found(&release, t, None)));
            }
        }
        Ok(None)
    }
}

/// The best-scoring track; the first of equals.
fn best_track<'t>(item: &CrateItem, tracks: &'t [ApiTrack]) -> Option<&'t ApiTrack> {
    let mut best: Option<(&ApiTrack, i32)> = None;
    for t in tracks {
        let score = title_score(item, &t.title, Some(&t.artist));
        if score > 0 && best.is_none_or(|(_, s)| score > s) {
            best = Some((t, score));
        }
    }
    best.map(|(t, _)| t)
}

fn found(release: &Release, track: &ApiTrack, via: Option<&str>) -> CrateResolution {
    CrateResolution {
        status: if track.playable {
            CrateStatus::Found
        } else {
            CrateStatus::NotFound
        },
        source: Some("bandcamp".into()),
        page_url: Some(
            track
                .track_url
                .clone()
                .unwrap_or_else(|| release.url.clone()),
        ),
        release_url: Some(release.url.clone()),
        track_id: Some(track.track_id),
        title: Some(track.title.clone()),
        artist: Some(track.artist.clone()),
        label: release.label.clone(),
        release_title: Some(release.title.clone()),
        released: release.release_date.map(|d| format_iso_date(d.date())),
        duration: Some(track.duration),
        via: via.map(str::to_owned),
        message: if track.playable {
            None
        } else {
            Some("On Bandcamp, but not streamable there: open it on Bandcamp".into())
        },
        ..CrateResolution::default()
    }
}

fn found_on_sound_cloud(sc: &SoundCloudTrack, via: &str) -> CrateResolution {
    CrateResolution {
        status: CrateStatus::Found,
        source: Some("soundcloud".into()),
        page_url: Some(sc.url.clone()),
        title: Some(sc.title.clone()),
        artist: sc.author.clone(),
        via: Some(via.to_owned()),
        ..CrateResolution::default()
    }
}

fn describe(best: Option<&DiscogsMatch>) -> Option<String> {
    let best = best?;
    let bits: Vec<&str> = [
        best.labels.first().map(String::as_str),
        best.released.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter(|b| !b.trim().is_empty())
    .collect();
    let tail = bits.join(", ");
    Some(format!(
        "{} – {}{}",
        best.artists,
        best.title,
        if tail.is_empty() {
            String::new()
        } else {
            format!(" ({tail})")
        }
    ))
}

fn same_url(a: Option<&str>, b: &str) -> bool {
    a.is_some_and(|a| track_url_key(a) == track_url_key(b))
}

fn host(url: &str) -> String {
    let full = if url.len() >= 4 && url[..4].eq_ignore_ascii_case("http") {
        url.to_owned()
    } else {
        format!("https://{url}")
    };
    url::Url::parse(&full)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    //! CrateResolverTests (CrateTests.cs) and the resolver cases of CrateResearchTests.
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::*;
    use crate::discover::api::{DiscogsCandidate, ReleaseRef};
    use crate::discover::crates::item_key;
    use crate::test_util::block_on;
    use crate::time::DateTimeOffset;

    /// A lookup that answers from a table and records what was asked: no network.
    #[derive(Default)]
    struct FakeLookup {
        calls: RefCell<Vec<String>>,
        discogs: HashMap<String, DiscogsLookup>,
        lists: HashMap<String, Vec<ReleaseRef>>,
        releases: HashMap<String, Release>,
        sound_cloud: HashMap<String, SoundCloudTrack>,
        discogs_status: Option<u16>,
    }

    fn not_found() -> DiscoverApiError {
        DiscoverApiError::new(404, "Bandcamp has no such page")
    }

    impl CrateLookup for FakeLookup {
        async fn discogs(
            &self,
            artist: &str,
            title: &str,
            release_id: Option<i64>,
        ) -> Result<DiscogsLookup, DiscoverApiError> {
            let id = release_id.map(|r| format!(" #{r}")).unwrap_or_default();
            self.calls
                .borrow_mut()
                .push(format!("discogs {artist} / {title}{id}"));
            if let Some(s) = self.discogs_status {
                return Err(DiscoverApiError::new(s, format!("HTTP {s}")));
            }
            let key = format!(
                "{title}{}",
                release_id.map(|r| format!("#{r}")).unwrap_or_default()
            );
            Ok(self
                .discogs
                .get(&key)
                .cloned()
                .unwrap_or_else(|| DiscogsLookup {
                    artist: artist.into(),
                    title: title.into(),
                    candidates: vec![],
                    ambiguous: false,
                    best: None,
                }))
        }

        async fn bandcamp_list(
            &self,
            page_url: &str,
        ) -> Result<ReleasesResponse, DiscoverApiError> {
            self.calls.borrow_mut().push(format!("list {page_url}"));
            let key = page_url
                .replace("/music", "")
                .trim_end_matches('/')
                .to_lowercase();
            let refs = self.lists.get(&key).ok_or_else(not_found)?;
            Ok(ReleasesResponse {
                source: "bandcamp".into(),
                page: format!("{key}/music"),
                releases: refs.clone(),
            })
        }

        async fn bandcamp_release(&self, release_url: &str) -> Result<Release, DiscoverApiError> {
            self.calls
                .borrow_mut()
                .push(format!("release {release_url}"));
            self.releases
                .get(&release_url.to_lowercase())
                .cloned()
                .ok_or_else(not_found)
        }

        async fn sound_cloud(
            &self,
            url: Option<&str>,
            _artist: &str,
            title: &str,
            uploader: Option<&str>,
        ) -> Result<Option<SoundCloudTrack>, DiscoverApiError> {
            let asked = url.map_or_else(
                || format!("{}/{title}", uploader.unwrap_or("")),
                str::to_owned,
            );
            self.calls.borrow_mut().push(format!("soundcloud {asked}"));
            Ok(self.sound_cloud.get(url.unwrap_or(title)).cloned())
        }
    }

    fn release(url: &str, title: &str, label: &str, tracks: &[(i64, &str, &str)]) -> Release {
        Release {
            source: "bandcamp".into(),
            url: url.into(),
            r#type: "album".into(),
            id: 1,
            title: title.into(),
            artist: "VA".into(),
            label: Some(label.into()),
            label_url: None,
            release_date: DateTimeOffset::parse("2025-10-31T00:00:00Z"),
            tags: vec![],
            tracks: (0..)
                .zip(tracks)
                .map(|(i, (id, t, a))| ApiTrack {
                    track_id: *id,
                    number: Some(i + 1),
                    title: (*t).into(),
                    artist: (*a).into(),
                    duration: 420.0,
                    track_url: Some(format!("{}-{i}", url.replace("/album/", "/track/"))),
                    isrc: None,
                    playable: true,
                })
                .collect(),
            album_url: None,
            streaming_limit: Some(3),
        }
    }

    fn rref(url: &str, id: i64, title: &str, artist: Option<&str>) -> ReleaseRef {
        ReleaseRef {
            url: url.into(),
            r#type: "album".into(),
            id: Some(id),
            title: title.into(),
            artist: artist.map(Into::into),
        }
    }

    fn sc(
        url: &str,
        title: &str,
        author: &str,
        id: i64,
        bandcamp: Option<Vec<String>>,
    ) -> SoundCloudTrack {
        SoundCloudTrack {
            url: url.into(),
            title: title.into(),
            author: Some(author.into()),
            track_id: Some(id),
            bandcamp_urls: bandcamp,
        }
    }

    fn item(artist: &str, title: &str, uploader: Option<&str>) -> CrateItem {
        CrateItem {
            uploader: uploader.map(Into::into),
            ..CrateItem::new(&item_key("c", artist, title), "c", artist, title)
        }
    }

    fn discogs_hit(title: &str, release: &str, bandcamp: &[&str]) -> DiscogsLookup {
        DiscogsLookup {
            artist: "x".into(),
            title: title.into(),
            candidates: vec![DiscogsCandidate {
                id: 7,
                artist: "Tengri".into(),
                title: release.into(),
                year: Some("2025".into()),
                labels: vec!["Forest Label".into()],
                catno: Some("FL1".into()),
                formats: vec!["File".into()],
                web_url: Some("https://www.discogs.com/release/7".into()),
                score: 6,
            }],
            ambiguous: false,
            best: Some(DiscogsMatch {
                id: 7,
                title: release.into(),
                artists: "Tengri".into(),
                labels: vec!["Forest Label".into()],
                released: Some("2025-10-31".into()),
                web_url: Some("https://www.discogs.com/release/7".into()),
                track_found: true,
                track_title: Some(title.into()),
                bandcamp_urls: bandcamp.iter().map(|s| (*s).into()).collect(),
            }),
        }
    }

    fn resolve(fake: &FakeLookup, item: &CrateItem) -> Result<CrateResolution, CrateError> {
        block_on(CrateResolver::new(fake).resolve(item, &mut |_| {}, None))
    }

    fn calls(fake: &FakeLookup) -> Vec<String> {
        fake.calls.borrow().clone()
    }

    #[test]
    fn discogs_gives_the_label_page_and_the_track_is_found_on_its_release() {
        let mut fake = FakeLookup::default();
        fake.discogs.insert(
            "Patch Hell".into(),
            discogs_hit(
                "Patch Hell",
                "Hell Patches EP",
                &["https://forestlabel.bandcamp.com/music"],
            ),
        );
        fake.lists.insert(
            "https://forestlabel.bandcamp.com".into(),
            vec![
                rref(
                    "https://forestlabel.bandcamp.com/album/other",
                    1,
                    "Other",
                    None,
                ),
                rref(
                    "https://forestlabel.bandcamp.com/album/hell-patches-ep",
                    2,
                    "Hell Patches EP",
                    Some("Tengri"),
                ),
            ],
        );
        let url = "https://forestlabel.bandcamp.com/album/hell-patches-ep";
        fake.releases.insert(
            url.into(),
            release(
                url,
                "Hell Patches EP",
                "Forest Label",
                &[
                    (11, "Intro", "Tengri"),
                    (12, "Patch Hell", "Tengri & Jahbo"),
                ],
            ),
        );

        let r = resolve(&fake, &item("Tengri & Jahbo", "Patch Hell", None)).unwrap();

        assert_eq!(r.status, CrateStatus::Found);
        assert_eq!(r.source.as_deref(), Some("bandcamp"));
        assert_eq!(r.track_id, Some(12));
        assert_eq!(r.via.as_deref(), Some("discogs"));
        assert_eq!(r.label.as_deref(), Some("Forest Label"));
        assert_eq!(
            r.discogs_url.as_deref(),
            Some("https://www.discogs.com/release/7")
        );
        assert_eq!(
            r.discogs_title.as_deref(),
            Some("Tengri – Hell Patches EP (Forest Label, 2025-10-31)")
        );
        assert_eq!(r.released.as_deref(), Some("2025-10-31"));
        // Only the release whose title fits was opened; Bandcamp's search was never asked.
        assert!(!calls(&fake).iter().any(|c| c.contains("/album/other")));
        assert!(!calls(&fake).iter().any(|c| c.contains("/search")));
    }

    #[test]
    fn without_discogs_a_checked_guess_of_the_artist_page_finds_a_compilation_track_titled_artist_dash_title()
     {
        let mut fake = FakeLookup::default();
        fake.lists.insert(
            "https://atriohm.bandcamp.com".into(),
            vec![rref(
                "https://atriohm.bandcamp.com/album/shesharka",
                1,
                "Shesharka",
                Some("Atriohm"),
            )],
        );
        let url = "https://atriohm.bandcamp.com/album/shesharka";
        fake.releases.insert(
            url.into(),
            release(
                url,
                "Shesharka",
                "Atriohm",
                &[(5, "Atriohm - Shesharka", "Various")],
            ),
        );

        let r = resolve(&fake, &item("Atriohm", "Shesharka", Some("Atriohm"))).unwrap();
        assert_eq!(r.status, CrateStatus::Found);
        assert_eq!(r.via.as_deref(), Some("guess"));
        assert_eq!(r.track_id, Some(5));
    }

    #[test]
    fn a_wrong_guess_is_not_found_and_says_what_was_tried() {
        let fake = FakeLookup::default();
        let r = resolve(&fake, &item("Nobot", "The Future", Some("Nobot"))).unwrap();
        assert_eq!(r.status, CrateStatus::NotFound);
        assert!(r.message.as_deref().unwrap().contains("nobot.bandcamp.com"));
        assert_eq!(
            calls(&fake)
                .iter()
                .filter(|c| c.starts_with("list "))
                .count(),
            1
        ); // uploader and artist are the same page
    }

    #[test]
    fn ambiguous_discogs_artists_ask_toni_to_pick_and_a_pick_resolves_through_that_release() {
        let mut fake = FakeLookup::default();
        let cand = |id: i64, artist: &str, title: &str, year: &str, label: &str| DiscogsCandidate {
            id,
            artist: artist.into(),
            title: title.into(),
            year: Some(year.into()),
            labels: vec![label.into()],
            catno: None,
            formats: vec!["File".into()],
            web_url: Some(format!("https://www.discogs.com/release/{id}")),
            score: 6,
        };
        fake.discogs.insert(
            "The Future".into(),
            DiscogsLookup {
                artist: "Nobot".into(),
                title: "The Future".into(),
                candidates: vec![
                    cand(1, "Nobot", "The Future", "2024", "Label A"),
                    cand(2, "Nobot (2)", "Futures", "2019", "Label B"),
                ],
                ambiguous: true,
                best: None,
            },
        );
        fake.discogs.insert(
            "The Future#1".into(),
            DiscogsLookup {
                artist: "Nobot".into(),
                title: "The Future".into(),
                candidates: vec![],
                ambiguous: false,
                best: Some(DiscogsMatch {
                    id: 1,
                    title: "The Future".into(),
                    artists: "Nobot".into(),
                    labels: vec!["Label A".into()],
                    released: Some("2024".into()),
                    web_url: None,
                    track_found: true,
                    track_title: Some("The Future".into()),
                    bandcamp_urls: vec!["https://labela.bandcamp.com/album/the-future".into()],
                }),
            },
        );
        let url = "https://labela.bandcamp.com/album/the-future";
        fake.releases.insert(
            url.into(),
            release(url, "The Future", "Label A", &[(99, "The Future", "Nobot")]),
        );

        let resolver = CrateResolver::new(&fake);
        let it = item("Nobot", "The Future", None);
        let r = block_on(resolver.resolve(&it, &mut |_| {}, None)).unwrap();
        assert_eq!(r.status, CrateStatus::Ambiguous);
        let candidates = r.candidates.unwrap();
        assert_eq!(candidates.len(), 2);

        let picked = block_on(resolver.pick(&it, &candidates[0], &mut |_| {})).unwrap();
        assert_eq!(picked.status, CrateStatus::Found);
        assert_eq!(picked.track_id, Some(99));
        assert_eq!(picked.via.as_deref(), Some("picked"));
    }

    #[test]
    fn a_pasted_album_url_picks_the_track_by_title_or_asks_which_one() {
        let mut fake = FakeLookup::default();
        let album = "https://muiminasounds.bandcamp.com/album/abyss";
        fake.releases.insert(
            album.into(),
            release(
                album,
                "Abyss",
                "Muimina Sounds",
                &[
                    (1, "Wail", "ITSA"),
                    (5, "Ululation", "Into The Screaming Abyss"),
                ],
            ),
        );
        let resolver = CrateResolver::new(&fake);

        let r = block_on(resolver.from_url(
            &item("Into The Screaming Abyss", "Ululation", None),
            album,
            &mut |_| {},
            true,
        ))
        .unwrap();
        assert_eq!(
            (r.status, r.track_id, r.via.as_deref()),
            (CrateStatus::Found, Some(5), Some("pasted"))
        );

        let other = block_on(resolver.from_url(
            &item("Someone", "Not There", None),
            album,
            &mut |_| {},
            true,
        ))
        .unwrap();
        assert_eq!(other.status, CrateStatus::Ambiguous);
        let candidates = other.candidates.unwrap();
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|c| c.kind == "bandcamp"));
    }

    #[test]
    fn soundcloud_is_asked_only_on_demand_and_a_pasted_soundcloud_url_is_found_there() {
        let mut fake = FakeLookup::default();
        fake.sound_cloud.insert(
            "Shesharka".into(),
            sc(
                "https://soundcloud.com/atriohm/shesharka",
                "Shesharka",
                "Atriohm",
                123,
                None,
            ),
        );
        fake.sound_cloud.insert(
            "https://soundcloud.com/x/y".into(),
            sc("https://soundcloud.com/x/y", "Y", "X", 1, None),
        );
        let resolver = CrateResolver::new(&fake);
        let it = item("Atriohm", "Shesharka", Some("Atriohm"));

        block_on(resolver.resolve(&it, &mut |_| {}, None)).unwrap();
        assert!(!calls(&fake).iter().any(|c| c.starts_with("soundcloud")));

        let found = block_on(resolver.sound_cloud(&it, &mut |_| {}))
            .unwrap()
            .unwrap();
        assert_eq!(
            (found.source.as_deref(), found.page_url.as_deref()),
            (
                Some("soundcloud"),
                Some("https://soundcloud.com/atriohm/shesharka")
            )
        );

        let pasted =
            block_on(resolver.from_url(&it, "https://soundcloud.com/x/y", &mut |_| {}, true))
                .unwrap();
        assert_eq!(
            (pasted.source.as_deref(), pasted.via.as_deref()),
            (Some("soundcloud"), Some("pasted"))
        );
    }

    #[test]
    fn a_bandcamp_buy_link_on_the_soundcloud_page_is_preferred_so_it_plays_in_the_bar() {
        let mut fake = FakeLookup::default();
        let album = "https://beatspace-parvati.bandcamp.com/album/uncharted-paths";
        fake.sound_cloud.insert(
            "Something Different".into(),
            sc(
                "https://soundcloud.com/codex-spiralis/something-different",
                "Something Different",
                "Codex Spiralis",
                1_853_600_883,
                Some(vec![album.into()]),
            ),
        );
        fake.releases.insert(
            album.into(),
            release(
                album,
                "Uncharted Paths",
                "Parvati Records",
                &[(77, "Something Different", "Codex Spiralis")],
            ),
        );

        let r = block_on(CrateResolver::new(&fake).sound_cloud(
            &item(
                "Codex Spiralis",
                "Something Different",
                Some("Codex Spiralis"),
            ),
            &mut |_| {},
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            (r.source.as_deref(), r.track_id, r.via.as_deref()),
            (Some("bandcamp"), Some(77), Some("soundcloud-link"))
        );
    }

    #[test]
    fn a_spent_limit_stops_instead_of_marking_tracks_not_found() {
        let fake = FakeLookup {
            discogs_status: Some(429),
            ..FakeLookup::default()
        };
        assert!(matches!(
            resolve(&fake, &item("A", "B", None)),
            Err(CrateError::Limit(_))
        ));
    }

    #[test]
    fn a_truncated_title_matches_the_start_of_the_real_one() {
        let mut fake = FakeLookup::default();
        let url = "https://noizebug.bandcamp.com/album/the-cosmos-welcomes-you";
        fake.lists.insert(
            "https://noizebug.bandcamp.com".into(),
            vec![rref(url, 1, "The Cosmos Welcomes You", Some("NoizeBug"))],
        );
        fake.releases.insert(
            url.into(),
            release(
                url,
                "The Cosmos Welcomes You",
                "NoizeBug",
                &[(
                    3,
                    "The Cosmos Welcomes You (Psilocybin Intelligence Remix)",
                    "NoizeBug",
                )],
            ),
        );
        let r = resolve(
            &fake,
            &item(
                "NoizeBug",
                "The Cosmos Welcomes You (Psilocybin Intellig… truncated)",
                Some("NoizeBug"),
            ),
        )
        .unwrap();
        assert_eq!(r.status, CrateStatus::Found);
        assert_eq!(r.track_id, Some(3));
    }

    // CrateResearchTests

    fn new_item() -> CrateItem {
        CrateItem::new(&item_key("c1", "A", "One"), "c1", "A", "One")
    }

    #[test]
    fn a_pasted_beatport_url_is_the_buy_link_and_is_never_fetched() {
        let fake = FakeLookup::default();
        let resolver = CrateResolver::new(&fake);
        let r = block_on(resolver.from_url(
            &new_item(),
            "https://www.beatport.com/track/one/42",
            &mut |_| {},
            false,
        ))
        .unwrap();
        assert_eq!(
            (
                r.status,
                r.source.as_deref(),
                r.beatport_url.as_deref(),
                r.via.as_deref()
            ),
            (
                CrateStatus::Found,
                Some("beatport"),
                Some("https://www.beatport.com/track/one/42"),
                Some("pasted")
            )
        );
        assert!(calls(&fake).is_empty());

        // Onto a Bandcamp find: added beside it, the Bandcamp stream stays.
        let mut it = new_item();
        it.resolution = Some(CrateResolution {
            status: CrateStatus::Found,
            source: Some("bandcamp".into()),
            page_url: Some("https://a.bandcamp.com/track/one".into()),
            track_id: Some(5),
            ..CrateResolution::default()
        });
        let both = block_on(resolver.from_url(
            &it,
            "https://www.beatport.com/track/one/42",
            &mut |_| {},
            true,
        ))
        .unwrap();
        assert_eq!(
            (
                both.source.as_deref(),
                both.track_id,
                both.beatport_url.as_deref()
            ),
            (
                Some("bandcamp"),
                Some(5),
                Some("https://www.beatport.com/track/one/42")
            )
        );

        assert!(matches!(
            block_on(resolver.from_url(
                &new_item(),
                "https://www.beatport.com/search?q=one",
                &mut |_| {},
                true
            )),
            Err(CrateError::Api(_))
        ));
    }

    #[test]
    fn with_soundcloud_off_a_soundcloud_url_is_refused_without_a_request() {
        let fake = FakeLookup::default();
        let e = block_on(CrateResolver::new(&fake).from_url(
            &new_item(),
            "https://soundcloud.com/a/one",
            &mut |_| {},
            false,
        ))
        .unwrap_err();
        assert_eq!(e.to_string(), "Paste a Bandcamp or Beatport URL");
        assert!(calls(&fake).is_empty());
    }

    #[test]
    fn not_found_words_name_no_discogs() {
        let r = resolve(&FakeLookup::default(), &new_item()).unwrap();
        assert_eq!(r.status, CrateStatus::NotFound);
        let message = r.message.unwrap();
        assert!(!message.contains("Discogs"));
        assert!(message.starts_with("Not found yet"));
    }

    #[test]
    fn progress_names_each_page_read() {
        let mut fake = FakeLookup::default();
        fake.lists
            .insert("https://atriohm.bandcamp.com".into(), vec![]);
        let mut said = Vec::new();
        let r = block_on(CrateResolver::new(&fake).resolve(
            &item("Atriohm", "X", None),
            &mut |s| said.push(s.to_owned()),
            None,
        ))
        .unwrap();
        assert_eq!(
            said,
            [
                "Searching Discogs…",
                "Reading atriohm.bandcamp.com on Bandcamp…"
            ]
        );
        assert_eq!(
            r.message.as_deref(),
            Some("Not found yet. Tried atriohm.bandcamp.com.")
        );
    }
}
