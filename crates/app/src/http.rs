//! `fetch` with a Bearer token, for the Drive API and the server's own API.
//! The token always goes in the header, never in the URL: a query parameter
//! lands in logs and history.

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
    send("GET", url, Some(token), None).await
}

/// POST `url`, empty body, with `Authorization: Bearer <token>`. Same-origin, so
/// the browser adds the `Origin` header the server checks.
#[cfg(target_arch = "wasm32")]
pub async fn post(url: &str, token: &str) -> Result<Response, String> {
    send("POST", url, Some(token), None).await
}

/// Any method, with an optional Bearer token and an optional body given as
/// `(content type, text)`. A relative `url` resolves against the page's base,
/// as `HttpClient` with the app's base address did.
pub async fn send(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<(&str, &str)>,
) -> Result<Response, String> {
    send_with(method, url, token, body, None).await
}

/// [`send`] with one more request header, given as `(name, value)`.
pub async fn send_with(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<(&str, &str)>,
    header: Option<(&str, &str)>,
) -> Result<Response, String> {
    #[cfg(target_arch = "wasm32")]
    {
        web::send(method, url, token, body, header).await
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (status, status_text, body) =
            crate::platform::native::fetch(method, url, token, body, header).await?;
        Ok(Response {
            status,
            status_text,
            body,
        })
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    use super::Response;
    use crate::browser;

    pub async fn send(
        method: &str,
        url: &str,
        token: Option<&str>,
        body: Option<(&str, &str)>,
        header: Option<(&str, &str)>,
    ) -> Result<Response, String> {
        let init = web_sys::RequestInit::new();
        init.set_method(method);
        let headers = web_sys::Headers::new().map_err(|e| browser::js_error_text(&e))?;
        if let Some(token) = token {
            headers
                .set("Authorization", &format!("Bearer {token}"))
                .map_err(|e| browser::js_error_text(&e))?;
        }
        if let Some((content_type, text)) = body {
            headers
                .set("Content-Type", content_type)
                .map_err(|e| browser::js_error_text(&e))?;
            init.set_body(&wasm_bindgen::JsValue::from_str(text));
        }
        if let Some((name, value)) = header {
            headers
                .set(name, value)
                .map_err(|e| browser::js_error_text(&e))?;
        }
        init.set_headers(&headers);
        let url = absolute(url);
        let request = web_sys::Request::new_with_str_and_init(&url, &init)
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

    /// A relative URL against `document.baseURI` (the app's `<base href>`), so
    /// "api/…" means the server's API from any page, as `HttpClient.BaseAddress` did.
    fn absolute(url: &str) -> String {
        if url.contains("://") {
            return url.to_owned();
        }
        browser::document()
            .and_then(|d| d.base_uri().ok().flatten())
            .and_then(|base| web_sys::Url::new_with_base(url, &base).ok())
            .map_or_else(|| url.to_owned(), |u| u.href())
    }
}
