//! Outbound HTTP behind a trait, so tests answer every call in process (C#'s `HttpMessageHandler`
//! fakes). Errors never carry the URL: tokeninfo's has the access token in it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use bytes::Bytes;
use futures_util::TryStreamExt;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone)]
pub struct OutRequest {
    pub method: Method,
    pub url: String,
    pub headers: HeaderMap,
    pub body: Option<Bytes>,
}

impl OutRequest {
    #[must_use]
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Self {
            method,
            url: url.into(),
            headers: HeaderMap::new(),
            body: None,
        }
    }

    #[must_use]
    pub fn get(url: impl Into<String>) -> Self {
        Self::new(Method::GET, url)
    }

    /// A POST with an `application/x-www-form-urlencoded` body.
    #[must_use]
    pub fn form<'a>(
        url: impl Into<String>,
        pairs: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs(pairs)
            .finish();
        let mut request = Self::new(Method::POST, url);
        request.headers.insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        request.body = Some(Bytes::from(body));
        request
    }

    /// Adds a header; a value that is not a valid header is dropped (C#'s `TryAddWithoutValidation` sent it anyway,
    /// but nothing we send is invalid).
    #[must_use]
    pub fn header(mut self, name: HeaderName, value: &str) -> Self {
        if let Ok(v) = HeaderValue::from_str(value) {
            self.headers.insert(name, v);
        }
        self
    }

    /// The form fields, for test fakes.
    #[must_use]
    pub fn form_fields(&self) -> Vec<(String, String)> {
        self.body
            .as_ref()
            .map(|b| form_urlencoded::parse(b).into_owned().collect())
            .unwrap_or_default()
    }
}

pub struct OutResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Body,
}

impl OutResponse {
    #[must_use]
    pub fn new(status: StatusCode, body: impl Into<Body>) -> Self {
        Self {
            status,
            headers: HeaderMap::new(),
            body: body.into(),
        }
    }

    /// The whole body as text (store pages and Google's JSON are small).
    pub async fn text(self) -> Result<String, TransportError> {
        let bytes = axum::body::to_bytes(self.body, 64 * 1024 * 1024)
            .await
            .map_err(|_| TransportError::Failed("body read failed".into()))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("timed out")]
    Timeout,
    #[error("{0}")]
    Failed(String),
}

pub trait Transport: Send + Sync {
    fn send(&self, request: OutRequest) -> BoxFuture<'_, Result<OutResponse, TransportError>>;
}

pub type SharedTransport = Arc<dyn Transport>;

/// The real thing.
pub struct ReqwestTransport(reqwest::Client);

impl ReqwestTransport {
    #[must_use]
    pub fn new(client: reqwest::Client) -> Self {
        Self(client)
    }
}

impl Transport for ReqwestTransport {
    fn send(&self, request: OutRequest) -> BoxFuture<'_, Result<OutResponse, TransportError>> {
        Box::pin(async move {
            let mut builder = self
                .0
                .request(request.method, &request.url)
                .headers(request.headers);
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            let response = builder.send().await.map_err(map_error)?;
            let status = response.status();
            let headers = response.headers().clone();
            let stream = response
                .bytes_stream()
                .map_err(|e| std::io::Error::other(e.without_url()));
            Ok(OutResponse {
                status,
                headers,
                body: Body::from_stream(stream),
            })
        })
    }
}

fn map_error(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::Timeout
    } else {
        TransportError::Failed(error.without_url().to_string())
    }
}

/// One transport per outbound purpose, configured as the C# named clients were.
pub struct Transports {
    /// Google's OAuth token and revoke endpoints (15 s).
    pub oauth: SharedTransport,
    /// tokeninfo and Drive's `about` (HttpClient's default 100 s).
    pub google_api: SharedTransport,
    /// Drive media relay: no total timeout (it would cut a long stream), no decompression.
    pub drive: SharedTransport,
    /// Store pages: no redirects followed, decompression on.
    pub bandcamp: SharedTransport,
    pub discogs: SharedTransport,
    pub soundcloud: SharedTransport,
    /// Spotify's accounts service and Web API, and the store its connections are kept in (15 s), no redirects
    /// followed.
    pub spotify: SharedTransport,
}

impl Transports {
    pub fn real() -> Result<Self, reqwest::Error> {
        let base = || reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
        let store = |secs| {
            base()
                .timeout(Duration::from_secs(secs))
                .redirect(reqwest::redirect::Policy::none())
                .build()
        };
        let wrap = |c: reqwest::Client| -> SharedTransport { Arc::new(ReqwestTransport::new(c)) };
        Ok(Self {
            oauth: wrap(base().timeout(Duration::from_secs(15)).build()?),
            google_api: wrap(base().timeout(Duration::from_secs(100)).build()?),
            drive: wrap(
                base()
                    .read_timeout(Duration::from_secs(100))
                    .no_gzip()
                    .no_brotli()
                    .no_deflate()
                    .build()?,
            ),
            bandcamp: wrap(store(20)?),
            discogs: wrap(store(20)?),
            soundcloud: wrap(store(15)?),
            spotify: wrap(store(15)?),
        })
    }

    /// Every purpose answered by one transport (tests).
    #[must_use]
    pub fn all(transport: SharedTransport) -> Self {
        Self {
            oauth: transport.clone(),
            google_api: transport.clone(),
            drive: transport.clone(),
            bandcamp: transport.clone(),
            discogs: transport.clone(),
            soundcloud: transport.clone(),
            spotify: transport,
        }
    }
}
