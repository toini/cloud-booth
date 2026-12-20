//! Toni's triage from before the app was deployed (`wwwroot/discover/starter.json`),
//! turned into ordinary log events once each (ADR 20261025-54 §4.3). The file is a
//! list of batches. A batch writes a "starter" event with its version, so a later
//! run, or another device reading the same log, never applies it again and never
//! undoes a change Toni made since. New entries go into a new batch.

use std::collections::HashSet;

use serde::Deserialize;

use super::crates::{
    CrateResolution, CrateStatus, CrateVerdict, is_beatport_url, item_key, verdict_of,
};
use super::seed_finder::{SeedKind, SeedOrigin, seed_key};
use super::state::{
    Decision, DiscoverEvent, DiscoverState, Pass1, is_watermark, research_may_resolve,
    track_url_key, url_track_key,
};
use crate::text::{eq_ignore_case, is_null_or_white_space, lower_invariant};
use crate::time::DateTimeOffset;

/// The starter list shipped with the app. It sits with the .NET app's static
/// files until that app is retired.
const BUNDLED: &str = include_str!("../../../../TraktorGoogleDrive/wwwroot/discover/starter.json");

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarterFile {
    #[serde(default)]
    pub batches: Vec<StarterBatch>,
}

impl StarterFile {
    /// `None` when the text is not a starter file.
    #[must_use]
    pub fn parse(json: &str) -> Option<Self> {
        serde_json::from_str(json).ok()
    }

    /// The starter list shipped with the app.
    #[must_use]
    pub fn bundled() -> Option<Self> {
        Self::parse(BUNDLED)
    }

    /// The events of every batch not yet in the log, in file order. A later batch
    /// may resolve items an earlier one adds in the same run, so the new items'
    /// keys are carried from batch to batch.
    #[must_use]
    pub fn events_for(&self, state: &DiscoverState) -> Vec<DiscoverEvent> {
        let mut added: HashSet<String> = HashSet::new();
        let mut events = Vec::new();
        for b in &self.batches {
            let batch = b.events_for(state, Some(&added));
            for e in &batch {
                if e.r#type == "crate-item"
                    && let Some(key) = &e.track_key
                {
                    added.insert(key.clone());
                }
            }
            events.extend(batch);
        }
        events
    }
}

/// A buy link found for a crate item outside the app (a web search for the
/// tracks Find left unresolved): a Bandcamp page, a Beatport track, or both.
/// Applied as a "crate-resolve" with via "research", only to an item Toni has
/// not resolved, pasted, picked or given a verdict.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResolutionEntry {
    #[serde(rename = "crate")]
    pub crate_id: String,
    /// The item's artist as the crate has it (its key), not a corrected spelling.
    pub artist: String,
    pub title: String,
    pub bandcamp: Option<String>,
    pub beatport: Option<String>,
    pub release: Option<String>,
    pub label: Option<String>,
    pub date: Option<String>,
    pub confidence: Option<String>,
    /// The search's own words, shown as a tooltip.
    pub note: Option<String>,
    /// A corrected artist ("Pepe's Bodega"); the key stays, the screenshot text goes into `item_note`.
    pub fix_artist: Option<String>,
    /// A corrected or completed title ("Self R…" → "Self Realization").
    pub fix_title: Option<String>,
    /// The item's note after this batch, shown on its row.
    pub item_note: Option<String>,
    /// A link that goes with the item's note ("Original for sale ↗").
    pub link: Option<String>,
    /// Free or name-your-price.
    pub free: Option<bool>,
}

/// A crate shipped with its tracks (ADR "Crates"): a friend's set, say.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CrateEntry {
    pub id: String,
    pub name: String,
    pub genre: String,
    pub note: Option<String>,
    pub tracks: Option<Vec<CrateTrackEntry>>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CrateTrackEntry {
    pub artist: String,
    pub title: String,
    pub uploader: Option<String>,
    pub release: Option<String>,
    pub track_number: Option<String>,
    pub bpm: Option<i32>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedEntry {
    pub kind: SeedKind,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub genre: String,
    #[serde(default)]
    pub url: Option<String>,
    /// "Heard through", a month or a day.
    #[serde(default)]
    pub watermark: Option<String>,
    #[serde(default)]
    pub origin: Option<SeedOrigin>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReleaseEntry {
    pub genre: String,
    pub label: Option<String>,
    pub release: String,
    pub release_title: Option<String>,
    pub artist: Option<String>,
    pub catalog: Option<String>,
    /// A store's own release id, e.g. "beatport:4930160", kept as a second key.
    pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TrackEntry {
    pub genre: String,
    pub label: Option<String>,
    pub release: String,
    pub release_title: Option<String>,
    pub track: String,
    pub pass1: Option<Pass1>,
    pub rating: Option<i32>,
    pub decision: Option<Decision>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StarterBatch {
    pub version: String,
    pub seeds: Option<Vec<SeedEntry>>,
    pub releases_heard: Option<Vec<ReleaseEntry>>,
    pub tracks: Option<Vec<TrackEntry>>,
    pub crates: Option<Vec<CrateEntry>>,
    pub resolutions: Option<Vec<ResolutionEntry>>,
}

fn event(r#type: &str) -> DiscoverEvent {
    DiscoverEvent::new(r#type, DateTimeOffset::default())
}

impl StarterBatch {
    /// `added_earlier`: crate items an earlier batch of the same run adds: new, so nothing of Toni's is on them.
    #[must_use]
    #[allow(clippy::too_many_lines)] // one loop per kind of entry, as in the C#
    pub fn events_for(
        &self,
        state: &DiscoverState,
        added_earlier: Option<&HashSet<String>>,
    ) -> Vec<DiscoverEvent> {
        if is_null_or_white_space(Some(&self.version))
            || state.starter_versions.contains(&self.version)
        {
            return Vec::new();
        }

        let mut events = Vec::new();
        for s in self.seeds.iter().flatten() {
            let key = seed_key(s.kind, &s.name, &s.genre);
            events.push(DiscoverEvent {
                seed_key: Some(key.clone()),
                kind: Some(s.kind),
                name: Some(s.name.clone()),
                genre: Some(s.genre.clone()),
                origin: Some(s.origin.unwrap_or(SeedOrigin::Import)),
                reason: s.reason.clone(),
                url: s.url.clone(),
                ..event("seed-add")
            });
            if s.url.is_some() {
                events.push(DiscoverEvent {
                    seed_key: Some(key.clone()),
                    url: s.url.clone(),
                    ..event("seed-url")
                });
            }
            if is_watermark(s.watermark.as_deref()) {
                events.push(DiscoverEvent {
                    seed_key: Some(key),
                    month: s.watermark.clone(),
                    ..event("watermark")
                });
            }
        }

        for r in self.releases_heard.iter().flatten() {
            // Title, label, artist and catalogue number let the same release on
            // another store count as heard too (ReleaseMatch).
            for key in [Some(canonical(&r.release)), r.id.clone()]
                .into_iter()
                .flatten()
            {
                if is_null_or_white_space(Some(&key)) {
                    continue;
                }
                events.push(DiscoverEvent {
                    release_url: Some(key),
                    release_title: r.release_title.clone(),
                    label: r.label.clone(),
                    artist: r.artist.clone(),
                    catalog: r.catalog.clone(),
                    genre: Some(r.genre.clone()),
                    ..event("release-heard")
                });
            }
        }

        for t in self.tracks.iter().flatten() {
            events.push(DiscoverEvent {
                track_key: Some(url_track_key(&t.track)),
                url: Some(canonical(&t.track)),
                release_url: Some(canonical(&t.release)),
                release_title: t.release_title.clone(),
                label: t.label.clone(),
                genre: Some(t.genre.clone()),
                // Until the release page is read, the slug stands in for the title.
                title: Some(title_from_slug(&t.track)),
                pass1: t.pass1,
                rating: t.rating,
                decision: t.decision,
                note: t.note.clone(),
                ..event("track")
            });
        }

        for c in self.crates.iter().flatten() {
            events.push(DiscoverEvent {
                crate_id: Some(c.id.clone()),
                name: Some(c.name.clone()),
                genre: Some(c.genre.clone()),
                note: c.note.clone(),
                ..event("crate-add")
            });
            let mut keys: HashSet<String> = HashSet::new();
            for (pos, t) in (0..).zip(c.tracks.iter().flatten()) {
                let mut key = item_key(&c.id, &t.artist, &t.title);
                let mut n = 2;
                while !keys.insert(key.clone()) {
                    key = format!("{}-{n}", item_key(&c.id, &t.artist, &t.title));
                    n += 1;
                }
                let notes: Vec<String> = [
                    t.note.clone(),
                    t.bpm.map(|b| format!("{b} BPM")),
                    t.track_number.as_ref().map(|no| format!("track {no}")),
                ]
                .into_iter()
                .flatten()
                .filter(|x| !is_null_or_white_space(Some(x)))
                .collect();
                events.push(DiscoverEvent {
                    crate_id: Some(c.id.clone()),
                    track_key: Some(key),
                    artist: Some(t.artist.clone()),
                    title: Some(t.title.clone()),
                    uploader: t.uploader.clone(),
                    release_title: t.release.clone(),
                    note: if notes.is_empty() {
                        None
                    } else {
                        Some(notes.join(" · "))
                    },
                    pos: Some(pos),
                    ..event("crate-item")
                });
            }
        }

        let mut added: HashSet<String> = added_earlier.cloned().unwrap_or_default();
        for e in &events {
            if e.r#type == "crate-item"
                && let Some(key) = &e.track_key
            {
                added.insert(key.clone());
            }
        }
        for r in self.resolutions.iter().flatten() {
            let key = item_key(&r.crate_id, &r.artist, &r.title);
            let known = state
                .crates
                .get(&r.crate_id)
                .and_then(|c| c.items.iter().find(|i| i.key == key));
            if known.is_none() && !added.contains(&key) {
                continue; // not in the list (removed, or never there)
            }
            // The item itself: a corrected artist or title, a note and its link. Not a verdict or a find, so always.
            if r.fix_artist.is_some()
                || r.fix_title.is_some()
                || r.item_note.is_some()
                || r.link.is_some()
            {
                events.push(DiscoverEvent {
                    crate_id: Some(r.crate_id.clone()),
                    track_key: Some(key.clone()),
                    artist: r.fix_artist.clone(),
                    title: r.fix_title.clone(),
                    note: r.item_note.clone(),
                    url: r.link.clone(),
                    ..event("crate-item")
                });
            }
            if known.is_some_and(|k| !research_may_resolve(k.resolution.as_ref())) {
                continue;
            }
            if state
                .tracks
                .get(&key)
                .is_some_and(|heard| verdict_of(Some(heard)) != CrateVerdict::Unheard)
            {
                continue;
            }
            if let Some(resolution) = resolution(r) {
                events.push(DiscoverEvent {
                    track_key: Some(key),
                    resolution: Some(resolution),
                    ..event("crate-resolve")
                });
            }
        }
        events.push(DiscoverEvent {
            name: Some(self.version.clone()),
            ..event("starter")
        });
        events
    }
}

/// A Bandcamp link plays once its page is read (on Listen); a Beatport-only find
/// is heard on Beatport. Without either, a search that came to nothing is "not
/// found" with its words, so Find all does not spend lookups on it again.
#[must_use]
pub fn resolution(r: &ResolutionEntry) -> Option<CrateResolution> {
    let bandcamp = r
        .bandcamp
        .as_deref()
        .filter(|u| https_host(u).is_some_and(|h| lower_invariant(&h).ends_with(".bandcamp.com")))
        .map(|u| u.trim().to_owned());
    let beatport = r
        .beatport
        .as_deref()
        .filter(|u| is_beatport_url(Some(u)))
        .map(|u| u.trim().to_owned());
    if bandcamp.is_none() && beatport.is_none() {
        return if is_null_or_white_space(r.note.as_deref())
            && is_null_or_white_space(r.item_note.as_deref())
        {
            None
        } else {
            Some(CrateResolution {
                status: CrateStatus::NotFound,
                via: Some("research".into()),
                message: r.note.clone().or_else(|| r.item_note.clone()),
                label: r.label.clone(),
                release_title: r.release.clone(),
                ..CrateResolution::default()
            })
        };
    }
    // "confirmed" (Toni or the page itself said so) or "high"; anything else is a search result not yet checked.
    let unsure = r
        .confidence
        .as_deref()
        .is_some_and(|c| !eq_ignore_case(c, "high") && !eq_ignore_case(c, "confirmed"));
    let message = unsure.then(|| {
        let tail = r
            .note
            .as_deref()
            .filter(|n| !n.is_empty())
            .map(|n| format!(". {n}"))
            .unwrap_or_default();
        format!("Found by a web search, not checked yet: make sure it is the right track{tail}")
    });
    Some(CrateResolution {
        status: CrateStatus::Found,
        source: Some(
            if bandcamp.is_some() {
                "bandcamp"
            } else {
                "beatport"
            }
            .into(),
        ),
        page_url: bandcamp.clone().or_else(|| beatport.clone()),
        release_url: bandcamp,
        beatport_url: beatport,
        title: Some(r.fix_title.clone().unwrap_or_else(|| r.title.clone())),
        artist: Some(r.fix_artist.clone().unwrap_or_else(|| r.artist.clone())),
        label: r.label.clone(),
        release_title: r.release.clone(),
        released: r.date.clone(),
        via: Some("research".into()),
        free: (r.free == Some(true)).then_some(true),
        message,
        ..CrateResolution::default()
    })
}

fn https_host(url: &str) -> Option<String> {
    let u = url::Url::parse(url.trim()).ok()?;
    if u.scheme() == "https" {
        u.host_str().map(str::to_owned)
    } else {
        None
    }
}

#[must_use]
pub fn canonical(url: &str) -> String {
    track_url_key(url)
}

/// "https://x.bandcamp.com/track/madtype-shadym" → "Madtype shadym".
#[must_use]
pub fn title_from_slug(track_url: &str) -> String {
    let canonical = canonical(track_url);
    let slug = canonical.rsplit('/').next().unwrap_or("");
    let mut chars = slug.chars();
    match chars.next() {
        None => track_url.to_owned(),
        Some(first) => first
            .to_uppercase()
            .chain(chars.as_str().replace('-', " ").chars())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    //! StarterListTests (StarterAndMatchTests.cs), the starter cases of
    //! CrateModelTests (CrateTests.cs) and the research cases of CrateResearchTests.
    use super::*;
    use crate::discover::crates::crate_of;
    use crate::discover::crates::{CrateItem, needs_reading};
    use crate::discover::queue::{OwnedIndex, ReleaseInfo, ReleaseTrack, build};
    use crate::time::parse_iso_date;

    fn real() -> StarterFile {
        StarterFile::bundled().unwrap()
    }

    fn applied(file: &StarterFile) -> DiscoverState {
        let mut state = DiscoverState::default();
        for e in file.events_for(&state) {
            state.apply(&e);
        }
        state
    }

    // StarterListTests

    #[test]
    fn the_shipped_starter_list_parses_and_applies_once() {
        let file = real();
        let state = applied(&file);

        let seed = &state.seeds[&seed_key(SeedKind::Label, "Carnivor Records", "H")];
        assert_eq!(seed.watermark.as_deref(), Some("2026-10-25"));
        assert_eq!(
            seed.bandcamp_url.as_deref(),
            Some("https://carnivorrecords.bandcamp.com")
        );
        assert_eq!(seed.origin, SeedOrigin::EtiLisaa);

        for heard in [
            "https://carnivorrecords.bandcamp.com/album/feeding-generation-z-ii",
            "https://carnivorrecords.bandcamp.com/album/feeding-generation-z",
            "https://carnivorrecords.bandcamp.com/album/elegies",
            "https://carnivorrecords.bandcamp.com/album/19th-century",
            "beatport:4930160",
        ] {
            assert!(state.heard_releases.contains(heard), "{heard}");
        }

        let picks: Vec<_> = state.tracks.values().collect();
        assert_eq!(picks.len(), 3);
        for t in &picks {
            assert_eq!(t.pass1, Some(Pass1::Maybe));
            assert_eq!(t.genre.as_deref(), Some("H"));
            assert_eq!(t.decision, None);
        }
        assert!(picks.iter().any(|t| t.track_url.as_deref()
            == Some("https://carnivorrecords.bandcamp.com/track/madtype-shadym-t-y-remix")));

        assert!(file.events_for(&state).is_empty()); // never twice
    }

    #[test]
    fn a_change_made_after_the_starter_is_never_undone() {
        let file = real();
        let mut events: Vec<DiscoverEvent> = (0..)
            .zip(file.events_for(&DiscoverState::default()))
            .map(|(i, e)| DiscoverEvent {
                at: DateTimeOffset::unix_epoch().add_seconds(i),
                ..e
            })
            .collect();
        let key = url_track_key("https://carnivorrecords.bandcamp.com/track/satanas");
        events.push(DiscoverEvent {
            track_key: Some(key.clone()),
            decision: Some(Decision::Skip),
            ..DiscoverEvent::new("track", DateTimeOffset::unix_epoch().add_minutes(60))
        });
        let state = DiscoverState::fold(&events);

        assert!(file.events_for(&state).is_empty());
        assert_eq!(state.tracks[&key].decision, Some(Decision::Skip));
    }

    #[test]
    fn a_whole_heard_release_never_queues_and_a_url_known_pick_stays_heard() {
        let mut state = applied(&real());
        let seed = seed_key(SeedKind::Label, "Carnivor Records", "H");
        state.apply(&DiscoverEvent {
            seed_key: Some(seed.clone()),
            month: Some("2020-01".into()),
            clear: Some(true),
            ..DiscoverEvent::new("watermark", DateTimeOffset::unix_epoch())
        });

        let r = |slug: &str, title: &str, date: &str, track_slugs: &[&str]| ReleaseInfo {
            source: "bandcamp".into(),
            url: format!("https://carnivorrecords.bandcamp.com/album/{slug}"),
            title: title.into(),
            artist: "VA".into(),
            label: Some("Carnivor Records".into()),
            date: parse_iso_date(date),
            tags: vec![],
            tracks: (0..)
                .zip(track_slugs)
                .map(|(i, s)| ReleaseTrack {
                    track_id: 100 + i + i64::try_from(title.len()).unwrap() * 10,
                    number: Some(i32::try_from(i).unwrap() + 1),
                    title: (*s).into(),
                    artist: "X".into(),
                    duration: 300.0,
                    track_url: Some(format!("https://carnivorrecords.bandcamp.com/track/{s}")),
                    playable: true,
                })
                .collect(),
            seed_key: seed.clone(),
        };

        let q = build(
            &state,
            "H",
            &[
                r(
                    "feeding-generation-z-ii",
                    "Feeding Generation Z II",
                    "2024-03-01",
                    &["satanas", "hunger"],
                ),
                r("new-one", "New One", "2026-11-02", &["satanas", "fresh"]),
            ],
            &OwnedIndex::default(),
        );

        let titles: Vec<_> = q.iter().map(|i| i.track.title.as_str()).collect();
        assert_eq!(titles, ["fresh"]);
    }

    #[test]
    fn titles_from_slugs() {
        assert_eq!(
            title_from_slug("https://x.bandcamp.com/track/madtype-shadym"),
            "Madtype shadym"
        );
        assert_eq!(title_from_slug("https://x.bandcamp.com/track/"), "Track");
        assert_eq!(title_from_slug(""), "");
    }

    // CrateModelTests

    #[test]
    fn the_shipped_crate_lands_under_p_with_all_70_tracks_once() {
        let file = real();
        let state = applied(&file);

        let crates = state.crates_of("P");
        assert_eq!(crates.len(), 1);
        let c = crates[0];
        assert_eq!(c.name, "Looney Boon Hug Halloween 2026");
        assert_eq!(c.items.len(), 70);
        assert_eq!(
            c.items.iter().map(|i| &i.key).collect::<HashSet<_>>().len(),
            70
        );
        assert_eq!(c.items[0].artist, "Tengri & Jahbo");
        assert_eq!(c.items[0].title, "Patch Hell");
        assert_eq!(c.items[0].uploader.as_deref(), Some("Tengri, Jahbo"));
        assert_eq!(c.items[69].artist, "Farebi Jalebi");
        assert!(state.crates_of("H").is_empty());
        // Nothing of it is a seed, a track to triage or a heard release of P.
        assert!(!state.seeds.values().any(|s| s.genre == "P"));
        assert!(!state.tracks.keys().any(|k| k.starts_with("crate:")));
        assert!(file.events_for(&state).is_empty());
    }

    #[test]
    fn crate_triage_never_reaches_the_genre_shortlist() {
        let mut state = applied(&real());
        let item = state.crates["looney-boon-hug-halloween-2026"].items[0].clone();
        state.apply(&DiscoverEvent {
            track_key: Some(item.key.clone()),
            pass1: Some(Pass1::Like),
            decision: Some(Decision::Buy),
            ..DiscoverEvent::new("track", DateTimeOffset::unix_epoch())
        });

        assert_eq!(
            crate_of(Some(&state.tracks[&item.key].key)),
            Some("looney-boon-hug-halloween-2026")
        );
        assert_eq!(state.tracks[&item.key].genre, None); // DiscoverService.Shortlist("P") filters on Genre == "P"
        assert!(build(&state, "P", &[], &OwnedIndex::default()).is_empty());
    }

    #[test]
    fn create_rename_delete_and_resolve_fold_from_events() {
        let at = DateTimeOffset::unix_epoch();
        let mut state = DiscoverState::fold(&[
            DiscoverEvent {
                crate_id: Some("c1".into()),
                name: Some("Set A".into()),
                genre: Some("Z".into()),
                ..DiscoverEvent::new("crate-add", at)
            },
            DiscoverEvent {
                crate_id: Some("c1".into()),
                track_key: Some("crate:c1:a--b".into()),
                artist: Some("A".into()),
                title: Some("B".into()),
                pos: Some(0),
                ..DiscoverEvent::new("crate-item", at.add_seconds(1))
            },
            DiscoverEvent {
                crate_id: Some("c1".into()),
                name: Some("Set A (gig)".into()),
                ..DiscoverEvent::new("crate-rename", at.add_seconds(2))
            },
            DiscoverEvent {
                track_key: Some("crate:c1:a--b".into()),
                resolution: Some(CrateResolution {
                    status: CrateStatus::Found,
                    source: Some("soundcloud".into()),
                    page_url: Some("https://soundcloud.com/a/b".into()),
                    ..CrateResolution::default()
                }),
                ..DiscoverEvent::new("crate-resolve", at.add_seconds(3))
            },
        ]);
        assert_eq!(state.crates["c1"].name, "Set A (gig)");
        assert_eq!(
            state.crates["c1"].items[0]
                .resolution
                .as_ref()
                .unwrap()
                .source
                .as_deref(),
            Some("soundcloud")
        );

        state.apply(&DiscoverEvent {
            track_key: Some("crate:c1:a--b".into()),
            clear: Some(true),
            ..DiscoverEvent::new("crate-resolve", at.add_seconds(4))
        });
        assert_eq!(state.crates["c1"].items[0].resolution, None);
        state.apply(&DiscoverEvent {
            crate_id: Some("c1".into()),
            ..DiscoverEvent::new("crate-remove", at.add_seconds(5))
        });
        assert!(state.crates_of("Z").is_empty());
    }

    #[test]
    fn a_resolution_survives_the_log_round_trip() {
        use crate::discover::crates::CrateCandidate;
        use crate::discover::state::{parse_log, serialize_log};
        let e = DiscoverEvent {
            track_key: Some("crate:c:x--y".into()),
            resolution: Some(CrateResolution {
                status: CrateStatus::Ambiguous,
                candidates: Some(vec![CrateCandidate {
                    kind: "discogs".into(),
                    title: "Patch Hell".into(),
                    artist: Some("Tengri (2)".into()),
                    label: Some("Forest Label".into()),
                    year: Some("2024".into()),
                    discogs_id: Some(42),
                    ..CrateCandidate::default()
                }]),
                ..CrateResolution::default()
            }),
            ..DiscoverEvent::new("crate-resolve", DateTimeOffset::unix_epoch())
        };
        let back = parse_log(&serialize_log(&[e]));
        assert_eq!(back.len(), 1);
        let r = back[0].resolution.as_ref().unwrap();
        assert_eq!(r.status, CrateStatus::Ambiguous);
        assert_eq!(r.candidates.as_ref().unwrap()[0].discogs_id, Some(42));
    }

    // CrateResearchTests

    const CRATE: &str = "c1";

    fn list(tracks: &[(&str, &str)]) -> CrateEntry {
        CrateEntry {
            id: CRATE.into(),
            name: "Set".into(),
            genre: "P".into(),
            note: None,
            tracks: Some(
                tracks
                    .iter()
                    .map(|(a, t)| CrateTrackEntry {
                        artist: (*a).into(),
                        title: (*t).into(),
                        ..CrateTrackEntry::default()
                    })
                    .collect(),
            ),
        }
    }

    fn crate_batch(version: &str, tracks: &[(&str, &str)]) -> StarterBatch {
        StarterBatch {
            version: version.into(),
            crates: Some(vec![list(tracks)]),
            ..StarterBatch::default()
        }
    }

    fn research(version: &str, entries: Vec<ResolutionEntry>) -> StarterBatch {
        StarterBatch {
            version: version.into(),
            resolutions: Some(entries),
            ..StarterBatch::default()
        }
    }

    fn entry(artist: &str, title: &str) -> ResolutionEntry {
        ResolutionEntry {
            crate_id: CRATE.into(),
            artist: artist.into(),
            title: title.into(),
            ..ResolutionEntry::default()
        }
    }

    fn bc(artist: &str, title: &str) -> ResolutionEntry {
        ResolutionEntry {
            bandcamp: Some("https://skogarna.bandcamp.com/track/x".into()),
            label: Some("Skogarna".into()),
            confidence: Some("high".into()),
            ..entry(artist, title)
        }
    }

    fn apply_all(state: &mut DiscoverState, file: &StarterFile) {
        let base = i64::try_from(state.starter_versions.len()).unwrap() * 1000;
        for (n, e) in (1..).zip(file.events_for(state)) {
            state.apply(&DiscoverEvent {
                at: DateTimeOffset::unix_epoch().add_seconds(n + base),
                ..e
            });
        }
    }

    fn item<'a>(state: &'a DiscoverState, artist: &str, title: &str) -> &'a CrateItem {
        let key = item_key(CRATE, artist, title);
        state.crates[CRATE]
            .items
            .iter()
            .find(|i| i.key == key)
            .unwrap()
    }

    #[test]
    fn research_resolves_items_added_by_an_earlier_batch_of_the_same_run_once() {
        let file = StarterFile {
            batches: vec![
                crate_batch("1", &[("A", "One"), ("B", "Two"), ("C", "Three")]),
                research(
                    "2",
                    vec![
                        bc("A", "One"),
                        ResolutionEntry {
                            beatport: Some("https://www.beatport.com/track/two/123456".into()),
                            confidence: Some("medium".into()),
                            ..entry("B", "Two")
                        },
                        ResolutionEntry {
                            note: Some("nothing found".into()),
                            ..entry("C", "Three")
                        },
                    ],
                ),
            ],
        };
        let mut state = DiscoverState::default();
        apply_all(&mut state, &file);

        let one = item(&state, "A", "One").resolution.clone().unwrap();
        assert_eq!(
            (
                one.source.as_deref(),
                one.via.as_deref(),
                one.page_url.as_deref()
            ),
            (
                Some("bandcamp"),
                Some("research"),
                Some("https://skogarna.bandcamp.com/track/x")
            )
        );
        assert_eq!(one.track_id, None); // read on Listen
        assert!(needs_reading(item(&state, "A", "One")));
        let two = item(&state, "B", "Two").resolution.clone().unwrap();
        assert_eq!(
            (two.source.as_deref(), two.beatport_url.as_deref()),
            (
                Some("beatport"),
                Some("https://www.beatport.com/track/two/123456")
            )
        );
        assert!(two.message.is_some()); // not certain: says so
        // No URL: not found, in the search's words, so Find all leaves it alone.
        let three = item(&state, "C", "Three").resolution.clone().unwrap();
        assert_eq!(
            (three.status, three.message.as_deref()),
            (CrateStatus::NotFound, Some("nothing found"))
        );
        assert!(state.starter_versions.contains("2"));
        assert!(file.events_for(&state).is_empty()); // applied once
    }

    #[test]
    fn research_never_overrides_what_toni_found_pasted_picked_or_judged() {
        let mut state = DiscoverState::default();
        apply_all(
            &mut state,
            &StarterFile {
                batches: vec![crate_batch(
                    "1",
                    &[
                        ("A", "Found"),
                        ("B", "Pasted"),
                        ("C", "Rated"),
                        ("D", "Missed"),
                        ("E", "Skipped"),
                    ],
                )],
            },
        );
        let day = DateTimeOffset::unix_epoch().add_minutes(24 * 60);
        let mut resolve = |artist: &str, title: &str, r: CrateResolution| {
            state.apply(&DiscoverEvent {
                track_key: Some(item_key(CRATE, artist, title)),
                resolution: Some(r),
                ..DiscoverEvent::new("crate-resolve", day)
            });
        };
        resolve(
            "A",
            "Found",
            CrateResolution {
                status: CrateStatus::Found,
                source: Some("bandcamp".into()),
                page_url: Some("https://a.bandcamp.com/track/found".into()),
                track_id: Some(1),
                via: Some("discogs".into()),
                ..CrateResolution::default()
            },
        );
        resolve(
            "B",
            "Pasted",
            CrateResolution {
                status: CrateStatus::Found,
                source: Some("beatport".into()),
                page_url: Some("https://www.beatport.com/track/p/1".into()),
                via: Some("pasted".into()),
                ..CrateResolution::default()
            },
        );
        resolve(
            "D",
            "Missed",
            CrateResolution {
                status: CrateStatus::NotFound,
                message: Some("Not found yet.".into()),
                ..CrateResolution::default()
            },
        );
        state.apply(&DiscoverEvent {
            track_key: Some(item_key(CRATE, "C", "Rated")),
            rating: Some(4),
            ..DiscoverEvent::new("track", day)
        });
        state.apply(&DiscoverEvent {
            track_key: Some(item_key(CRATE, "E", "Skipped")),
            pass1: Some(Pass1::Skip),
            ..DiscoverEvent::new("track", day)
        });

        let batch = research(
            "2",
            vec![
                bc("A", "Found"),
                bc("B", "Pasted"),
                bc("C", "Rated"),
                bc("D", "Missed"),
                bc("E", "Skipped"),
                bc("Z", "Not in the list"),
            ],
        );
        let events = batch.events_for(&state, None);

        let resolved: Vec<_> = events
            .iter()
            .filter(|e| e.r#type == "crate-resolve")
            .map(|e| e.track_key.clone().unwrap())
            .collect();
        assert_eq!(resolved, [item_key(CRATE, "D", "Missed")]);
        assert_eq!(events.last().unwrap().r#type, "starter");
    }

    #[test]
    fn a_research_event_folded_after_toni_s_paste_from_another_device_loses() {
        let at = DateTimeOffset::unix_epoch();
        let key = item_key(CRATE, "A", "One");
        let state = DiscoverState::fold(&[
            DiscoverEvent {
                crate_id: Some(CRATE.into()),
                name: Some("Set".into()),
                genre: Some("P".into()),
                ..DiscoverEvent::new("crate-add", at)
            },
            DiscoverEvent {
                crate_id: Some(CRATE.into()),
                track_key: Some(key.clone()),
                artist: Some("A".into()),
                title: Some("One".into()),
                ..DiscoverEvent::new("crate-item", at)
            },
            DiscoverEvent {
                track_key: Some(key.clone()),
                resolution: Some(CrateResolution {
                    status: CrateStatus::Found,
                    source: Some("bandcamp".into()),
                    page_url: Some("https://mine.bandcamp.com/track/one".into()),
                    track_id: Some(9),
                    via: Some("pasted".into()),
                    ..CrateResolution::default()
                }),
                ..DiscoverEvent::new("crate-resolve", at.add_seconds(1))
            },
            DiscoverEvent {
                track_key: Some(key),
                resolution: resolution(&bc("A", "One")),
                ..DiscoverEvent::new("crate-resolve", at.add_seconds(2))
            },
        ]);
        assert_eq!(
            state.crates[CRATE].items[0]
                .resolution
                .as_ref()
                .unwrap()
                .page_url
                .as_deref(),
            Some("https://mine.bandcamp.com/track/one")
        );
    }

    #[test]
    fn the_shipped_research_batch_resolves_the_crate_and_corrects_its_titles_once() {
        let file = real();
        let state = applied(&file);
        let c = &state.crates["looney-boon-hug-halloween-2026"];
        let by_key = |artist: &str, title: &str| {
            let key = item_key(&c.id, artist, title);
            c.items.iter().find(|i| i.key == key).unwrap()
        };

        assert_eq!(c.items.len(), 70);
        assert_eq!(
            by_key("Ianuaria & Muscaria", "Bioport")
                .resolution
                .as_ref()
                .unwrap()
                .page_url
                .as_deref(),
            Some("https://muscaria1.bandcamp.com/track/bioport")
        );
        assert_eq!(
            by_key("Seraburayka & Fear Disorder", "Self R… (truncated)").title,
            "Self Realization"
        );
        let ululation = by_key("Into The Screaming Abyss", "Ululation");
        assert_eq!(
            (ululation.artist.as_str(), ululation.title.as_str()),
            ("Pepe's Bodega", "Into The Screaming Abyss - Ululation")
        );
        assert!(ululation.note.as_deref().unwrap().contains("screenshot"));
        assert_eq!(
            by_key("The Hierophants (Via Axis, Purist & Yachay)", "(truncated)").title,
            "Swamp Encounter"
        );
        assert_eq!(
            by_key(
                "NoizeBug",
                "The Cosmos Welcomes You (Psilocybin Intellig… truncated)"
            )
            .title,
            "The Cosmos Welcomes You"
        );
        assert_eq!(by_key("Koobluda", "NOT UR KIND!").title, "Not Your Kind!");
        let gidra = by_key("Gidra", "Spider Skunk (Edit 4)");
        assert_eq!(
            gidra.resolution.as_ref().unwrap().status,
            CrateStatus::NotFound
        );
        assert!(
            gidra
                .link
                .as_deref()
                .unwrap()
                .starts_with("https://beatspace-parvati.bandcamp.com/")
        );
        let free = c
            .items
            .iter()
            .filter(|i| {
                i.resolution.as_ref().and_then(|r| r.free) == Some(true)
                    || i.note.as_deref().is_some_and(|n| n.contains("Free on"))
            })
            .count();
        assert_eq!(free, 3);
        let found = c
            .items
            .iter()
            .filter(|i| {
                i.resolution.as_ref().is_some_and(|r| {
                    r.status == CrateStatus::Found && r.via.as_deref() == Some("research")
                })
            })
            .count();
        assert!(found >= 45, "{found}");
        assert!(!state.tracks.keys().any(|k| k.starts_with("crate:"))); // no verdicts shipped
        assert!(file.events_for(&state).is_empty());
    }
}
