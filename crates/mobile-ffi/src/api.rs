//! Our server's routes a native client uses (`docs/specs/api.md`): device sign-in, token refresh,
//! device sign-out, and cast tickets for stream URLs (ADR 20261220-52).

use serde_json::{Value, json};

use crate::TgdError;
use crate::http::{Http, HttpRequest, HttpResponse};

/// What `POST /api/auth/device/code` hands back. The device session is a credential: store it
/// encrypted and never log it, which is why this type has no `Debug`.
#[derive(uniffi::Record)]
pub struct DeviceSignIn {
    pub device_session: String,
    pub access_token: String,
    pub expires_in_seconds: i64,
}

/// What `POST /api/auth/token` with `Authorization: Device` hands back. `device_session` is the same
/// session resealed: store it in place of the old one.
#[derive(uniffi::Record)]
pub struct AccessGrant {
    pub access_token: String,
    pub expires_in_seconds: i64,
    pub device_session: Option<String>,
}

/// A stream URL for one Drive file: `/api/proxy/cast/{id}?ticket=`. The URL is a bearer credential
/// for that file for four hours, so it has no `Debug` either.
#[derive(uniffi::Record)]
pub struct StreamTicket {
    pub url: String,
    pub expires_at_ms: i64,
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
            .map_err(|message| TgdError::Network { message })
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
        let id = percent_encoding::utf8_percent_encode(file_id, percent_encoding::NON_ALPHANUMERIC);
        let t: String = form_urlencoded::byte_serialize(ticket.as_bytes()).collect();
        Ok(StreamTicket {
            url: self.url(&format!("/api/proxy/cast/{id}?ticket={t}")),
            expires_at_ms: v.get("expiresAt").and_then(Value::as_i64).unwrap_or(0),
        })
    }
}
