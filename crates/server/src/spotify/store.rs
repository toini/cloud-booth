//! Where a person's Spotify connection is kept (ADR 20261222-46, amendment 2026-12-26): one Firestore document
//! per Google account, through Firestore's REST API as the service's own account.
//!
//! The document's name is the account's user key, an HMAC the server computes from the identity it verified. Its
//! `sealed` field only opens with the server's key. A connection that ended leaves `ended`, a time without a
//! token. `expires` is Firestore's TTL field, which deletes the document. Errors say what failed, never a name.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use http::{Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::clock::SharedClock;
use crate::transport::{OutRequest, OutResponse, SharedTransport, TransportError};

const FIRESTORE: &str = "https://firestore.googleapis.com";
const METADATA: &str = "http://metadata.google.internal";
const COLLECTION: &str = "spotify_connections";
const TOKEN_LEAD: Duration = Duration::minutes(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// The document changed since it was read: read it again.
    Conflict,
    Unavailable,
}

/// What a document says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    /// A connection, sealed.
    Sealed(String),
    /// No connection since this time (Unix seconds).
    Ended(i64),
}

#[derive(Debug, Clone)]
pub struct Document {
    /// `None` when neither field can be read.
    pub content: Option<Content>,
    /// Firestore's `updateTime`: names this state of the document in a conditional write.
    pub version: String,
}

/// The state a write replaces.
#[derive(Debug, Clone, Copy)]
pub enum Replacing<'a> {
    Anything,
    Nothing,
    Version(&'a str),
}

pub struct Store {
    transport: SharedTransport,
    clock: SharedClock,
    /// `https://firestore.googleapis.com/v1/{database}/documents/{collection}`.
    documents: String,
    token_url: String,
    token: Mutex<Option<(String, DateTime<Utc>)>>,
}

impl Store {
    /// `database`: `projects/{project}/databases/{database}`. `endpoint` replaces both Google hosts in tests.
    #[must_use]
    pub fn new(
        database: &str,
        endpoint: Option<&str>,
        transport: SharedTransport,
        clock: SharedClock,
    ) -> Self {
        let firestore = endpoint.unwrap_or(FIRESTORE);
        let metadata = endpoint.unwrap_or(METADATA);
        Self {
            transport,
            clock,
            documents: format!("{firestore}/v1/{database}/documents/{COLLECTION}"),
            token_url: format!(
                "{metadata}/computeMetadata/v1/instance/service-accounts/default/token"
            ),
            token: Mutex::new(None),
        }
    }

    pub async fn get(&self, user: &str) -> Result<Option<Document>, StoreError> {
        let url = format!("{}/{user}", self.documents);
        let (status, body) = self.call(OutRequest::get(url)).await?;
        if status == StatusCode::NOT_FOUND && !missing_database(&body) {
            return Ok(None);
        }
        if !status.is_success() {
            return Err(refused(status, &body));
        }
        let version = version(&body)?;
        let fields = &body["fields"];
        let content = if let Some(sealed) = fields["sealed"]["stringValue"].as_str() {
            Some(Content::Sealed(sealed.to_owned()))
        } else {
            fields["ended"]["timestampValue"]
                .as_str()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
                .map(|t| Content::Ended(t.timestamp()))
        };
        Ok(Some(Document { content, version }))
    }

    /// Writes the whole document. Returns its new version.
    pub async fn put(
        &self,
        user: &str,
        content: &Content,
        expires: i64,
        replacing: Replacing<'_>,
    ) -> Result<String, StoreError> {
        let condition = match replacing {
            Replacing::Anything => None,
            Replacing::Nothing => Some(("currentDocument.exists", "false")),
            Replacing::Version(v) => Some(("currentDocument.updateTime", v)),
        };
        // Every field is named, so one that is not in `fields` is deleted: an ended connection keeps no token.
        let query = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(["sealed", "ended", "expires"].map(|f| ("updateMask.fieldPaths", f)))
            .extend_pairs(condition)
            .finish();
        let url = format!("{}/{user}?{query}", self.documents);
        let (name, value) = match content {
            Content::Sealed(s) => ("sealed", json!({ "stringValue": s })),
            Content::Ended(at) => ("ended", json!({ "timestampValue": timestamp(*at) })),
        };
        let fields = json!({ name: value, "expires": { "timestampValue": timestamp(expires) } });
        let mut request =
            OutRequest::new(Method::PATCH, url).header(header::CONTENT_TYPE, "application/json");
        request.body = Some(json!({ "fields": fields }).to_string().into());
        let (status, body) = self.call(request).await?;
        if status.is_success() {
            return version(&body);
        }
        let conditional = condition.is_some() && !missing_database(&body);
        let lost = matches!(status, StatusCode::CONFLICT | StatusCode::NOT_FOUND)
            || body["error"]["status"] == "FAILED_PRECONDITION";
        if conditional && lost {
            return Err(StoreError::Conflict);
        }
        Err(refused(status, &body))
    }

    async fn call(&self, request: OutRequest) -> Result<(StatusCode, Value), StoreError> {
        let token = self.token().await?;
        let request = request.header(header::AUTHORIZATION, &format!("Bearer {token}"));
        let response = self.send(request).await?;
        if response.status == StatusCode::UNAUTHORIZED {
            *self.token.lock().await = None;
        }
        read(response).await
    }

    /// The service account's own access token, from the metadata server every Cloud Run instance has.
    async fn token(&self) -> Result<String, StoreError> {
        let mut held = self.token.lock().await;
        if let Some((token, until)) = held.as_ref()
            && *until > self.clock.now()
        {
            return Ok(token.clone());
        }
        let request = OutRequest::get(&self.token_url)
            .header(header::HeaderName::from_static("metadata-flavor"), "Google");
        let (status, body) = read(self.send(request).await?).await?;
        let (Some(token), Some(seconds)) =
            (body["access_token"].as_str(), body["expires_in"].as_i64())
        else {
            return Err(refused(status, &Value::Null));
        };
        let until = self.clock.now() + Duration::seconds(seconds.clamp(0, 86_400)) - TOKEN_LEAD;
        *held = Some((token.to_owned(), until));
        Ok(token.to_owned())
    }

    /// Sends, and once more when the connection failed: one kept open may have died while the instance slept.
    /// A write that did arrive the first time then answers `Conflict`, and the caller reads what it wrote.
    async fn send(&self, request: OutRequest) -> Result<OutResponse, StoreError> {
        let failed = |e: TransportError| {
            tracing::warn!(error = %e, "The connection store did not answer");
            StoreError::Unavailable
        };
        match self.transport.send(request.clone()).await {
            Err(TransportError::Failed(_)) => self.transport.send(request).await.map_err(failed),
            answer => answer.map_err(failed),
        }
    }
}

async fn read(response: OutResponse) -> Result<(StatusCode, Value), StoreError> {
    let status = response.status;
    let text = response.text().await.map_err(|_| StoreError::Unavailable)?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

fn version(body: &Value) -> Result<String, StoreError> {
    body["updateTime"]
        .as_str()
        .map(str::to_owned)
        .ok_or(StoreError::Unavailable)
}

/// A database that is not there answers 404 like a document that is not there. It must not read as "nobody
/// is connected".
fn missing_database(body: &Value) -> bool {
    body["error"]["message"]
        .as_str()
        .is_some_and(|m| m.starts_with("The database"))
}

/// Google's status code only: its message names the document.
fn refused(status: StatusCode, body: &Value) -> StoreError {
    let error = body["error"]["status"].as_str().unwrap_or("unknown");
    tracing::warn!(
        status = status.as_u16(),
        error,
        "The connection store refused"
    );
    StoreError::Unavailable
}

fn timestamp(seconds: i64) -> String {
    DateTime::from_timestamp(seconds, 0)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}
