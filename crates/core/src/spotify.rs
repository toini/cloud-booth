//! Toni's Spotify playlists and liked tracks, as the server hands them to the pages (ADR 20261222-46).
//!
//! The Web API's answers are read here into the few fields the pages show; everything else is dropped on the
//! server. These types are for display and for opening Spotify. They are deliberately not `Track`s or
//! playlist entries: a Spotify track must never reach the player's queue, the DJ engine, Cast or the car.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `GET /api/spotify/status`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// A Spotify account is connected on this browser or device.
    pub connected: bool,
    /// When Spotify ends the connection (Unix seconds): six months after the sign-in, whatever is used.
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub owner: String,
    /// `None` when Spotify gives no count (a playlist whose tracks it won't list for us).
    pub total: Option<u32>,
    /// The playlist's page on open.spotify.com.
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Track,
    Episode,
    /// A file on one of the user's own computers, added in the Spotify app. The Web API has only its name.
    Local,
    /// Spotify lists the entry but no longer has the track.
    Gone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub kind: Kind,
    pub title: String,
    pub artists: String,
    pub album: String,
    pub duration_ms: Option<u64>,
    pub explicit: bool,
    /// Why Spotify won't play it here (`market`, `product`, `explicit`), when it says so.
    pub restriction: Option<String>,
    /// The track's page on open.spotify.com.
    pub url: Option<String>,
}

/// One page of a list. `next` is the offset of the following page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: Option<u32>,
    pub next: Option<u32>,
}

/// A link is shown only when it goes to Spotify's own site.
fn spotify_url(object: &Value) -> Option<String> {
    let url = object["external_urls"]["spotify"].as_str()?;
    url.starts_with("https://open.spotify.com/")
        .then(|| url.to_owned())
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or("").to_owned()
}

fn count(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|n| u32::try_from(n).ok())
}

/// A Spotify id, as it may go into a request path: base62 only.
#[must_use]
pub fn is_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A paging object. `offset` is what we asked for: the next page starts after the entries Spotify returned,
/// null ones included.
fn page<T>(answer: &Value, offset: u32, read: impl Fn(&Value) -> Option<T>) -> Option<Page<T>> {
    let raw = answer["items"].as_array()?;
    let returned = u32::try_from(raw.len()).ok()?;
    let next =
        (answer["next"].is_string() && returned > 0).then(|| offset.saturating_add(returned));
    Some(Page {
        items: raw.iter().filter_map(read).collect(),
        total: count(&answer["total"]),
        next,
    })
}

/// `GET /me/playlists`. `None` when the answer is not a page.
#[must_use]
pub fn playlists(answer: &Value, offset: u32) -> Option<Page<Playlist>> {
    page(answer, offset, |p| {
        let id = p["id"].as_str().filter(|id| is_id(id))?;
        // `tracks` is the deprecated name of `items` (February 2026).
        let total = count(&p["items"]["total"]).or_else(|| count(&p["tracks"]["total"]));
        Some(Playlist {
            id: id.to_owned(),
            name: text(&p["name"]),
            owner: text(&p["owner"]["display_name"]),
            total,
            url: spotify_url(p),
        })
    })
}

/// `GET /playlists/{id}/items` and `GET /me/tracks`. An entry Spotify cannot describe stays in the list as
/// [`Kind::Gone`], so the list never looks shorter than it is.
#[must_use]
pub fn tracks(answer: &Value, offset: u32) -> Option<Page<Track>> {
    page(answer, offset, |entry| {
        // A playlist's entries hold `item` (`track` before February 2026), saved tracks hold `track`.
        let t = if entry["item"].is_object() {
            &entry["item"]
        } else {
            &entry["track"]
        };
        Some(track(t, entry["is_local"].as_bool() == Some(true)))
    })
}

fn track(t: &Value, local_entry: bool) -> Track {
    let local = local_entry || t["is_local"].as_bool() == Some(true);
    let kind = if !t.is_object() {
        Kind::Gone
    } else if local {
        Kind::Local
    } else if t["type"].as_str() == Some("episode") {
        Kind::Episode
    } else {
        Kind::Track
    };
    let artists = match t["artists"].as_array() {
        Some(list) => list
            .iter()
            .filter_map(|a| a["name"].as_str())
            .filter(|n| !n.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        None => text(&t["show"]["name"]),
    };
    Track {
        kind,
        title: text(&t["name"]),
        artists,
        album: text(&t["album"]["name"]),
        duration_ms: t["duration_ms"].as_u64(),
        explicit: t["explicit"].as_bool() == Some(true),
        restriction: t["restrictions"]["reason"].as_str().map(str::to_owned),
        url: if local { None } else { spotify_url(t) },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_playlists_with_the_new_and_the_old_count() {
        let answer = json!({ "total": 3, "next": "https://api.spotify.com/v1/me/playlists?offset=3", "items": [
            { "id": "abc123", "name": "Warm up", "owner": { "display_name": "Someone" }, "items": { "total": 12 },
              "external_urls": { "spotify": "https://open.spotify.com/playlist/abc123" } },
            { "id": "def456", "name": "Old shape", "owner": {}, "tracks": { "total": 4 },
              "external_urls": { "spotify": "https://evil.example/playlist" } },
            null,
        ]});
        let page = playlists(&answer, 0).unwrap();
        assert_eq!(page.total, Some(3));
        // Null entries count towards the next offset.
        assert_eq!(page.next, Some(3));
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].total, Some(12));
        assert_eq!(
            page.items[0].url.as_deref(),
            Some("https://open.spotify.com/playlist/abc123")
        );
        assert_eq!(page.items[1].total, Some(4));
        assert_eq!(page.items[1].url, None);
    }

    #[test]
    fn reads_every_kind_of_entry_and_drops_none() {
        let song = json!({ "type": "track", "id": "t1", "name": "One", "artists": [{ "name": "A" }, { "name": "B" }],
            "album": { "name": "LP" }, "duration_ms": 61000, "explicit": true,
            "external_urls": { "spotify": "https://open.spotify.com/track/t1" } });
        let answer = json!({ "total": 6, "next": null, "items": [
            { "is_local": false, "item": song },
            { "track": { "type": "track", "name": "Saved", "artists": [], "restrictions": { "reason": "market" } } },
            { "is_local": true, "item": { "type": "track", "name": "Mine", "artists": [{ "name": "Me" }],
                "external_urls": { "spotify": "https://open.spotify.com/track/x" } } },
            { "item": { "type": "episode", "name": "Talk", "show": { "name": "Show" } } },
            { "item": null },
        ]});
        let page = tracks(&answer, 100).unwrap();
        assert_eq!(page.next, None);
        let kinds: Vec<Kind> = page.items.iter().map(|t| t.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::Track,
                Kind::Track,
                Kind::Local,
                Kind::Episode,
                Kind::Gone
            ]
        );
        assert_eq!(page.items[0].artists, "A, B");
        assert_eq!(page.items[0].duration_ms, Some(61000));
        assert!(page.items[0].explicit);
        assert_eq!(page.items[1].restriction.as_deref(), Some("market"));
        assert_eq!(page.items[2].url, None);
        assert_eq!(page.items[3].artists, "Show");
    }

    #[test]
    fn an_answer_that_is_not_a_page_is_refused() {
        assert!(tracks(&json!({ "error": "x" }), 0).is_none());
        // `next` with nothing returned would page for ever.
        assert_eq!(
            tracks(&json!({ "items": [], "next": "more" }), 5)
                .unwrap()
                .next,
            None
        );
    }

    #[test]
    fn ids_are_base62() {
        assert!(is_id("37i9dQZF1DX"));
        for bad in ["", "../me", "a/b", "a?b", &"a".repeat(65)] {
            assert!(!is_id(bad), "{bad:?}");
        }
    }
}
