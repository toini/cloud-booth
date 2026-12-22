//! Our server's routes a native client uses (`docs/specs/api.md`): device sign-in, token refresh,
//! device sign-out, and cast tickets for stream URLs (ADR 20261220-52).

use serde_json::{Value, json};

use crate::TgdError;
use crate::http::{Http, HttpRequest, HttpResponse};

// These three hold credentials, so they are UniFFI objects with getters rather than records: a record
// becomes a Kotlin data class whose `toString()` would print the secret into any log line. Nor do
// they implement `Debug`.

/// What `POST /api/auth/device/code` hands back. Store the device session encrypted; never log it.
#[derive(uniffi::Object)]
pub struct DeviceSignIn {
    pub(crate) device_session: String,
    pub(crate) access_token: String,
    pub(crate) expires_in_seconds: i64,
}

#[uniffi::export]
impl DeviceSignIn {
    pub fn device_session(&self) -> String {
        self.device_session.clone()
    }
    pub fn access_token(&self) -> String {
        self.access_token.clone()
    }
    pub fn expires_in_seconds(&self) -> i64 {
        self.expires_in_seconds
    }
}

/// What `POST /api/auth/token` with `Authorization: Device` hands back. `device_session` is the same
/// session resealed: store it in place of the old one.
#[derive(uniffi::Object)]
pub struct AccessGrant {
    pub(crate) access_token: String,
    pub(crate) expires_in_seconds: i64,
    pub(crate) device_session: Option<String>,
}

#[uniffi::export]
impl AccessGrant {
    pub fn access_token(&self) -> String {
        self.access_token.clone()
    }
    pub fn expires_in_seconds(&self) -> i64 {
        self.expires_in_seconds
    }
    pub fn device_session(&self) -> Option<String> {
        self.device_session.clone()
    }
}

/// A stream URL for one Drive file: `/api/proxy/cast/{id}?ticket=`, a bearer credential for that file
/// for four hours.
#[derive(uniffi::Object)]
pub struct StreamTicket {
    pub(crate) url: String,
    pub(crate) expires_at_ms: i64,
}

#[uniffi::export]
impl StreamTicket {
    pub fn url(&self) -> String {
        self.url.clone()
    }
    pub fn expires_at_ms(&self) -> i64 {
        self.expires_at_ms
    }
}

/// A pairing in progress (`POST /api/auth/pair/start`, ADR 20261220-52 amendment 2026-12-21): show
/// [`Pairing::code`] and a QR code of [`Pairing::url`], then poll with this object. The poll secret
/// stays inside it.
#[derive(uniffi::Object)]
pub struct Pairing {
    pub(crate) code: String,
    pub(crate) poll_secret: String,
    pub(crate) url: String,
    pub(crate) expires_in_seconds: i64,
    pub(crate) interval_seconds: i64,
}

#[uniffi::export]
impl Pairing {
    /// `XXXX-XXXX`, to show.
    pub fn code(&self) -> String {
        self.code.clone()
    }
    /// The approve page, `<server>/pair?code=…`, for the QR code and to show.
    pub fn url(&self) -> String {
        self.url.clone()
    }
    pub fn expires_in_seconds(&self) -> i64 {
        self.expires_in_seconds
    }
    pub fn interval_seconds(&self) -> i64 {
        self.interval_seconds.max(1)
    }
    /// The QR code of [`Pairing::url`], one string per row, `1` dark and `0` light, without the quiet
    /// zone (leave four modules of margin when drawing it).
    pub fn qr_rows(&self) -> Vec<String> {
        qr_rows(&self.url)
    }
}

/// `text` as QR rows of `1` (dark) and `0`; empty when it does not fit a QR code.
#[must_use]
pub fn qr_rows(text: &str) -> Vec<String> {
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else {
        return Vec::new();
    };
    let width = code.width();
    code.to_colors()
        .chunks(width)
        .map(|row| {
            row.iter()
                .map(|c| if *c == qrcode::Color::Dark { '1' } else { '0' })
                .collect()
        })
        .collect()
}

/// Where a pairing stands.
#[derive(uniffi::Enum)]
pub enum PairingStatus {
    /// Not approved yet: poll again after [`Pairing::interval_seconds`].
    Pending,
    /// Approved: store the device session as after any sign-in.
    Approved {
        sign_in: std::sync::Arc<DeviceSignIn>,
    },
    /// Expired, unknown or already collected: start again.
    Expired,
}

pub struct Api<'a> {
    pub http: &'a dyn Http,
    pub base: &'a str,
}

fn error_code(response: &HttpResponse) -> String {
    response
        .json()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// The server's error answers, mapped to what the app does next.
fn server_error(response: &HttpResponse) -> TgdError {
    let code = error_code(response);
    match (response.status, code.as_str()) {
        (401, _) => TgdError::SignedOut,
        (403, "not_allowed") => TgdError::NotAllowed,
        (status, _) => TgdError::Server { status, code },
    }
}

fn str_field(v: &Value, name: &str) -> Result<String, TgdError> {
    v.get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| TgdError::Server {
            status: 200,
            code: format!("missing {name}"),
        })
}

impl Api<'_> {
    fn send(&self, request: HttpRequest) -> Result<HttpResponse, TgdError> {
        self.http
            .send(request)
            .map_err(|detail| TgdError::Network { detail })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    pub fn device_sign_in(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
        client_id: &str,
    ) -> Result<DeviceSignIn, TgdError> {
        let response = self.send(HttpRequest::post_json(
            self.url("/api/auth/device/code"),
            &json!({
                "code": code,
                "code_verifier": code_verifier,
                "redirect_uri": redirect_uri,
                "client_id": client_id,
            }),
        ))?;
        if !response.is_success() {
            return Err(server_error(&response));
        }
        let v = response.json().unwrap_or_default();
        Ok(DeviceSignIn {
            device_session: str_field(&v, "device_session")?,
            access_token: str_field(&v, "access_token")?,
            expires_in_seconds: v.get("expires_in").and_then(Value::as_i64).unwrap_or(0),
        })
    }

    pub fn pair_start(&self, name: &str) -> Result<Pairing, TgdError> {
        let response = self.send(HttpRequest::post_json(
            self.url("/api/auth/pair/start"),
            &json!({ "name": name }),
        ))?;
        if !response.is_success() {
            return Err(server_error(&response));
        }
        let v = response.json().unwrap_or_default();
        Ok(Pairing {
            code: str_field(&v, "code")?,
            poll_secret: str_field(&v, "poll_secret")?,
            url: self.url(&str_field(&v, "path")?),
            expires_in_seconds: v.get("expires_in").and_then(Value::as_i64).unwrap_or(600),
            interval_seconds: v.get("interval").and_then(Value::as_i64).unwrap_or(3),
        })
    }

    pub fn pair_poll(&self, pairing: &Pairing) -> Result<PairingStatus, TgdError> {
        let response = self.send(HttpRequest::post_json(
            self.url("/api/auth/pair/poll"),
            &json!({ "poll_secret": pairing.poll_secret }),
        ))?;
        if response.status == 400 && error_code(&response) == "expired" {
            return Ok(PairingStatus::Expired);
        }
        if !response.is_success() {
            return Err(server_error(&response));
        }
        let v = response.json().unwrap_or_default();
        if v.get("status").and_then(Value::as_str) != Some("approved") {
            return Ok(PairingStatus::Pending);
        }
        Ok(PairingStatus::Approved {
            sign_in: std::sync::Arc::new(DeviceSignIn {
                device_session: str_field(&v, "device_session")?,
                access_token: str_field(&v, "access_token")?,
                expires_in_seconds: v.get("expires_in").and_then(Value::as_i64).unwrap_or(0),
            }),
        })
    }

    pub fn refresh(&self, device_session: &str, force: bool) -> Result<AccessGrant, TgdError> {
        let response = self.send(
            HttpRequest::post_json(self.url("/api/auth/token"), &json!({ "force": force }))
                .header("authorization", format!("Device {device_session}")),
        )?;
        if !response.is_success() {
            return Err(server_error(&response));
        }
        let v = response.json().unwrap_or_default();
        Ok(AccessGrant {
            access_token: str_field(&v, "access_token")?,
            expires_in_seconds: v.get("expires_in").and_then(Value::as_i64).unwrap_or(0),
            device_session: v
                .get("device_session")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        })
    }

    pub fn sign_out(&self, device_session: &str) -> Result<(), TgdError> {
        let response = self.send(
            HttpRequest::post_json(self.url("/api/auth/device/logout"), &json!({}))
                .header("authorization", format!("Device {device_session}")),
        )?;
        // Already signed out is signed out.
        if response.is_success() || response.status == 401 {
            Ok(())
        } else {
            Err(server_error(&response))
        }
    }

    /// Where a store preview streams from: `path` is the server's own preview route (`/api/proxy/discover/…`).
    /// The address is signed, so it is never logged.
    pub fn preview_url(&self, access_token: &str, path: &str) -> Result<String, TgdError> {
        if !path.starts_with(crate::PREVIEW_PATH) {
            return Err(TgdError::Config {
                detail: "not a preview".to_owned(),
            });
        }
        let response = self.send(HttpRequest::get(self.url(path)).bearer(access_token))?;
        match response.status {
            200..=299 => {}
            401 => return Err(TgdError::Unauthorized),
            status => {
                return Err(TgdError::Server {
                    status,
                    code: error_code(&response),
                });
            }
        }
        str_field(&response.json().unwrap_or_default(), "url")
    }

    /// No `Origin` header: the server then checks the token itself (ADR 20261220-52 note).
    pub fn mint(
        &self,
        access_token: &str,
        file_id: &str,
        token_expires_at_ms: Option<i64>,
    ) -> Result<StreamTicket, TgdError> {
        let mut body = json!({ "fileId": file_id });
        if let Some(ms) = token_expires_at_ms {
            body["tokenExpiresAt"] = ms.into();
        }
        let response = self.send(
            HttpRequest::post_json(self.url("/api/cast/tickets"), &body).bearer(access_token),
        )?;
        match response.status {
            200..=299 => {}
            // The access token was refused: refresh it and mint again.
            401 | 403 => return Err(TgdError::Unauthorized),
            status => {
                return Err(TgdError::Server {
                    status,
                    code: error_code(&response),
                });
            }
        }
        let v = response.json().unwrap_or_default();
        let ticket = str_field(&v, "ticket")?;
        let id = percent_encoding::utf8_percent_encode(file_id, crate::URI_DATA);
        let t: String = form_urlencoded::byte_serialize(ticket.as_bytes()).collect();
        Ok(StreamTicket {
            url: self.url(&format!("/api/proxy/cast/{id}?ticket={t}")),
            expires_at_ms: v.get("expiresAt").and_then(Value::as_i64).unwrap_or(0),
        })
    }
}
