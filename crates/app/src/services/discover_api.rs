//! `DiscoverApi` and `CrateApi`: the server's Discover endpoints. The browser
//! cannot read store pages itself (no CORS), so the server fetches them, one
//! at a time and only when asked (ADR 20261025-54, decision 1).

use serde::de::DeserializeOwned;
use tgd_core::discover::api::{
    DiscogsLookup, DiscoverApiError, Release, ReleasesResponse, SoundCloudTrack, StatusResponse,
};
use tgd_core::discover::crate_resolver::CrateLookup;

use crate::browser::escape_data;
use crate::http;
use crate::services::auth;

async fn token() -> Result<String, DiscoverApiError> {
    auth::get_token()
        .await
        .filter(|t| !t.is_empty())
        .ok_or_else(|| DiscoverApiError::new(401, "Signed out"))
}

async fn fetch(path: &str) -> Result<http::Response, DiscoverApiError> {
    let token = token().await?;
    http::send("GET", path, Some(&token), None)
        .await
        .map_err(|e| DiscoverApiError::new(0, format!("The server did not answer: {e}")))
}

fn parse<T: DeserializeOwned>(response: &http::Response) -> Result<T, DiscoverApiError> {
    serde_json::from_slice(&response.body).map_err(|e| {
        DiscoverApiError::new(
            response.status,
            format!("The server's answer did not parse: {e}"),
        )
    })
}

/// `DiscoverApi.GetAsync`: Bandcamp's words for a failed status.
async fn get<T: DeserializeOwned>(path: &str) -> Result<T, DiscoverApiError> {
    let response = fetch(path).await?;
    if response.ok() {
        parse(&response)
    } else {
        Err(DiscoverApiError::for_status(response.status))
    }
}

pub async fn list_releases(
    seed_url: &str,
    refresh: bool,
) -> Result<ReleasesResponse, DiscoverApiError> {
    get(&format!(
        "api/discover/bandcamp/releases?url={}{}",
        escape_data(seed_url),
        if refresh { "&refresh=true" } else { "" }
    ))
    .await
}

pub async fn get_release(release_url: &str) -> Result<Release, DiscoverApiError> {
    get(&format!(
        "api/discover/bandcamp/release?url={}",
        escape_data(release_url)
    ))
    .await
}

/// Bandcamp requests the server made today and its daily cap: for the cost of "Add all".
pub async fn status() -> Result<StatusResponse, DiscoverApiError> {
    get("api/discover/status").await
}

/// `CrateApi.GetAsync`: the store's name and the server's own error words.
async fn get_store<T: DeserializeOwned>(path: &str, store: &str) -> Result<T, DiscoverApiError> {
    let response = fetch(path).await?;
    if response.ok() {
        return parse(&response);
    }
    let error = serde_json::from_slice::<serde_json::Value>(&response.body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_owned));
    let message = match response.status {
        429 => {
            error.unwrap_or_else(|| format!("{store}'s request limit is spent; try again later"))
        }
        403 => "This account is not allowed to use Discover".to_owned(),
        401 => "Signed out".to_owned(),
        404 => error.unwrap_or_else(|| format!("{store} has nothing there")),
        400 => error.unwrap_or_else(|| "Not a lookup the server accepts".to_owned()),
        other => error.unwrap_or_else(|| format!("{store} lookup failed (HTTP {other})")),
    };
    Err(DiscoverApiError::new(response.status, message))
}

/// The crate resolver's view of the server.
pub struct CrateApi;

impl CrateLookup for CrateApi {
    async fn discogs(
        &self,
        artist: &str,
        title: &str,
        release_id: Option<i64>,
    ) -> Result<DiscogsLookup, DiscoverApiError> {
        let mut path = format!(
            "api/discover/discogs/lookup?artist={}&title={}",
            escape_data(artist),
            escape_data(title)
        );
        if let Some(id) = release_id {
            path.push_str(&format!("&release={id}"));
        }
        get_store(&path, "Discogs").await
    }

    async fn bandcamp_list(&self, page_url: &str) -> Result<ReleasesResponse, DiscoverApiError> {
        list_releases(page_url, false).await
    }

    async fn bandcamp_release(&self, release_url: &str) -> Result<Release, DiscoverApiError> {
        get_release(release_url).await
    }

    async fn sound_cloud(
        &self,
        url: Option<&str>,
        artist: &str,
        title: &str,
        uploader: Option<&str>,
    ) -> Result<Option<SoundCloudTrack>, DiscoverApiError> {
        let path = match url {
            Some(u) => format!("api/discover/soundcloud/find?url={}", escape_data(u)),
            None => {
                let mut p = format!(
                    "api/discover/soundcloud/find?artist={}&title={}",
                    escape_data(artist),
                    escape_data(title)
                );
                if let Some(up) = uploader.filter(|u| !u.trim().is_empty()) {
                    p.push_str(&format!("&uploader={}", escape_data(up)));
                }
                p
            }
        };
        match get_store(&path, "SoundCloud").await {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.status == 404 => Ok(None),
            Err(e) => Err(e),
        }
    }
}
