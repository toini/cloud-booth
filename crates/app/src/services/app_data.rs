//! `AppDataStore`: the Drive `appDataFolder`, a per-app hidden folder in Toni's
//! own Drive (ADR 20261025-54 §8, S-A). Needs the `drive.appdata` scope, which
//! auth.js requests alongside `drive.readonly`. Nothing here touches his visible Drive.

use crate::browser::escape_data;
use crate::http;

const API: &str = "https://www.googleapis.com/drive/v3/files";
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/files";
const BOUNDARY: &str = "tgd-discover-boundary";

/// A failed appData call. The variants are the .NET exception types.
#[derive(Clone, Debug, thiserror::Error)]
pub enum AppDataError {
    /// `AppDataScopeException`: the token has no `drive.appdata` scope yet.
    #[error("{0}")]
    Scope(String),
    /// `DriveAuthException`.
    #[error("{0}")]
    Auth(String),
    /// `DriveRequestException`.
    #[error("{0}")]
    Request(String),
    /// `HttpRequestException`: no answer at all.
    #[error("{0}")]
    Network(String),
}

#[derive(Clone, Debug)]
pub struct AppFile {
    pub id: String,
    pub name: String,
}

/// Every appData file whose name starts with `prefix`.
pub async fn list(prefix: &str, token: &str) -> Result<Vec<AppFile>, AppDataError> {
    let mut files = Vec::new();
    let mut page: Option<String> = None;
    loop {
        let q = escape_data(&format!(
            "name contains '{}' and trashed = false",
            prefix.replace('\'', "\\'")
        ));
        let mut url = format!(
            "{API}?spaces=appDataFolder&q={q}&fields=nextPageToken,files(id,name,modifiedTime)&pageSize=200"
        );
        if let Some(p) = &page {
            url.push_str(&format!("&pageToken={}", escape_data(p)));
        }
        let response = http::get(&url, token)
            .await
            .map_err(AppDataError::Network)?;
        check(&response, "Listing Discover data")?;
        let json: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|e| AppDataError::Request(format!("Listing Discover data: {e}")))?;
        for f in json
            .get("files")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let Some(id) = f.get("id").and_then(|v| v.as_str()) else {
                continue;
            };
            if !name.starts_with(prefix) {
                continue;
            }
            files.push(AppFile {
                id: id.to_owned(),
                name: name.to_owned(),
            });
        }
        page = json
            .get("nextPageToken")
            .and_then(|v| v.as_str())
            .map(str::to_owned);
        if page.is_none() {
            return Ok(files);
        }
    }
}

pub async fn read(file_id: &str, token: &str) -> Result<String, AppDataError> {
    let url = format!("{API}/{}?alt=media", escape_data(file_id));
    let response = http::get(&url, token)
        .await
        .map_err(AppDataError::Network)?;
    check(&response, "Reading Discover data")?;
    Ok(response.text())
}

/// Creates `name` in appDataFolder. Returns its id.
pub async fn create(name: &str, content: &str, token: &str) -> Result<String, AppDataError> {
    let metadata = serde_json::json!({
        "name": name,
        "parents": ["appDataFolder"],
        "mimeType": "application/x-ndjson",
    })
    .to_string();
    let body = format!(
        "--{BOUNDARY}\r\nContent-Type: application/json; charset=utf-8\r\n\r\n{metadata}\r\n--{BOUNDARY}\r\nContent-Type: application/x-ndjson; charset=utf-8\r\n\r\n{content}\r\n--{BOUNDARY}--\r\n"
    );
    let content_type = format!("multipart/related; boundary=\"{BOUNDARY}\"");
    let url = format!("{UPLOAD}?uploadType=multipart&fields=id");
    let response = http::send("POST", &url, Some(token), Some((&content_type, &body)))
        .await
        .map_err(AppDataError::Network)?;
    check(&response, "Saving Discover data")?;
    let json: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|e| AppDataError::Request(format!("Saving Discover data: {e}")))?;
    json.get("id")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
        .ok_or_else(|| AppDataError::Request("Saving Discover data: no id".to_owned()))
}

/// Replaces the content of a file this device owns. Drive has no append.
pub async fn update(file_id: &str, content: &str, token: &str) -> Result<(), AppDataError> {
    let url = format!(
        "{UPLOAD}/{}?uploadType=media&fields=id",
        escape_data(file_id)
    );
    let response = http::send(
        "PATCH",
        &url,
        Some(token),
        Some(("application/x-ndjson; charset=utf-8", content)),
    )
    .await
    .map_err(AppDataError::Network)?;
    check(&response, "Saving Discover data")
}

fn check(response: &http::Response, what: &str) -> Result<(), AppDataError> {
    if response.ok() {
        return Ok(());
    }
    let mut body = response.text();
    if body.chars().count() > 300 {
        body = body.chars().take(300).collect::<String>() + "…";
    }
    // A token from before this feature has drive.readonly only: Drive answers
    // 403 insufficientPermissions / ACCESS_TOKEN_SCOPE_INSUFFICIENT.
    if response.status == 403
        && (body.to_lowercase().contains("insufficient") || body.contains("SCOPE"))
    {
        return Err(AppDataError::Scope(format!(
            "{what}: this sign-in has no permission for app data yet"
        )));
    }
    if response.status == 401 {
        return Err(AppDataError::Auth(format!("{what}: HTTP 401")));
    }
    Err(AppDataError::Request(format!(
        "{what}: HTTP {} {body}",
        response.status
    )))
}
