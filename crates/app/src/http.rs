//! `fetch` with a Bearer token, for the Drive API and our own endpoints. The token always goes in the
//! header, never in the URL: a query parameter lands in logs and history.

use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use crate::browser;

/// A response: status, reason and body bytes.
pub struct Response {
    pub status: u16,
    pub status_text: String,
    pub body: Vec<u8>,
}

impl Response {
    #[must_use]
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// GET `url` with `Authorization: Bearer <token>`. `Err` is a network failure
/// (no answer at all), carrying the browser's message.
pub async fn get(url: &str, token: &str) -> Result<Response, String> {
    send("GET", url, token).await
}

/// POST `url`, empty body, with `Authorization: Bearer <token>`. Same-origin, so
/// the browser adds the `Origin` header the server checks.
pub async fn post(url: &str, token: &str) -> Result<Response, String> {
    send("POST", url, token).await
}

async fn send(method: &str, url: &str, token: &str) -> Result<Response, String> {
    let init = web_sys::RequestInit::new();
    init.set_method(method);
    let headers = web_sys::Headers::new().map_err(|e| browser::js_error_text(&e))?;
    headers
        .set("Authorization", &format!("Bearer {token}"))
        .map_err(|e| browser::js_error_text(&e))?;
    init.set_headers(&headers);
    let request = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|e| browser::js_error_text(&e))?;
    let window = browser::window().ok_or_else(|| "no window".to_owned())?;
    let response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|e| browser::js_error_text(&e))?;
    let response: web_sys::Response = response
        .dyn_into()
        .map_err(|e| browser::js_error_text(&e))?;
    let status = response.status();
    let status_text = response.status_text();
    let body = match response.array_buffer() {
        Ok(p) => match JsFuture::from(p).await {
            Ok(buf) => js_sys::Uint8Array::new(&buf).to_vec(),
            Err(_) => Vec::new(),
        },
        Err(_) => Vec::new(),
    };
    Ok(Response {
        status,
        status_text,
        body,
    })
}
