//! Request helpers shared by the endpoints: the three origin checks, cookies, the client address,
//! JSON bodies read the way ASP.NET's binder read them, and JSON answers.

use std::net::{IpAddr, SocketAddr};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value;

/// Where the Cast Default Media Receiver is served from: its fetches carry that page's origin.
pub const CAST_RECEIVER_HOST: &str = "www.gstatic.com";

/// The host the request was addressed to (`request.Host.Host`): the Host header without its port.
#[must_use]
pub fn request_host(headers: &HeaderMap, uri: &http::Uri) -> String {
    let raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .or_else(|| uri.authority().map(|a| a.as_str().to_owned()))
        .unwrap_or_default();
    strip_port(&raw).to_owned()
}

fn strip_port(authority: &str) -> &str {
    if authority.starts_with('[') {
        // [::1]:5000 → [::1]
        return authority
            .find(']')
            .map_or(authority, |end| &authority[..=end]);
    }
    authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &header::HeaderName) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// The host of an absolute URL (C#'s `Uri.TryCreate(..., Absolute)` then `.Host`).
fn url_host(value: &str) -> Option<String> {
    let parsed = url::Url::parse(value).ok()?;
    parsed.host_str().map(str::to_owned)
}

/// **strict**: `Origin` present and naming this host (`RemoteAuth.IsSameOrigin`).
#[must_use]
pub fn is_same_origin(headers: &HeaderMap, host: &str) -> bool {
    let origin = header_str(headers, &header::ORIGIN);
    !origin.is_empty() && url_host(origin).is_some_and(|h| h.eq_ignore_ascii_case(host))
}

/// **loose** (the Drive and Cast proxies): `Origin`, else `Referer`, must name this host or the Cast
/// receiver's; a request with neither passes.
#[must_use]
pub fn is_allowed_proxy_caller(headers: &HeaderMap, host: &str) -> bool {
    let allowed = |value: &str| {
        url_host(value).is_some_and(|h| {
            h.eq_ignore_ascii_case(host) || h.eq_ignore_ascii_case(CAST_RECEIVER_HOST)
        })
    };
    let origin = header_str(headers, &header::ORIGIN);
    if !origin.is_empty() {
        return allowed(origin);
    }
    let referer = header_str(headers, &header::REFERER);
    if !referer.is_empty() {
        return allowed(referer);
    }
    true
}

/// The Bandcamp audio route's check: `Origin`, else `Referer`, must name this host (no Cast receiver);
/// neither header passes.
#[must_use]
pub fn is_same_site_or_direct(headers: &HeaderMap, host: &str) -> bool {
    let mut value = header_str(headers, &header::ORIGIN);
    if value.is_empty() {
        value = header_str(headers, &header::REFERER);
    }
    if value.is_empty() {
        return true;
    }
    url_host(value).is_some_and(|h| h.eq_ignore_ascii_case(host))
}

/// A request cookie, first of its name, percent-decoded as ASP.NET's cookie collection did.
#[must_use]
pub fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| k.trim() == name)
        .map(|(_, v)| {
            let v = v.trim().trim_matches('"');
            percent_encoding::percent_decode_str(v)
                .decode_utf8_lossy()
                .into_owned()
        })
}

#[must_use]
pub fn has_cookie(headers: &HeaderMap, name: &str) -> bool {
    cookie(headers, name).is_some()
}

/// The client's address as ASP.NET saw it after `UseForwardedHeaders` (X-Forwarded-For, forward limit 1:
/// the rightmost entry), else the socket's peer, else "unknown".
#[must_use]
pub fn client_ip<B>(request: &Request<B>) -> String {
    if let Some(forwarded) = request
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .rfind(|v| !v.is_empty())
    {
        if let Ok(ip) = forwarded.parse::<IpAddr>() {
            return ip.to_string();
        }
        if let Ok(addr) = forwarded.parse::<SocketAddr>() {
            return addr.ip().to_string();
        }
    }
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or_else(|| "unknown".to_owned(), |c| c.0.ip().to_string())
}

/// `Authorization: <scheme> <value>`, scheme matched case-sensitively unless `ignore_case`; the value trimmed.
#[must_use]
pub fn authorization<'a>(
    headers: &'a HeaderMap,
    scheme: &str,
    ignore_case: bool,
) -> Option<&'a str> {
    let header = header_str(headers, &header::AUTHORIZATION);
    let prefix_len = scheme.len() + 1;
    if header.len() < prefix_len || !header.is_char_boundary(prefix_len) {
        return None;
    }
    let (prefix, rest) = header.split_at(prefix_len);
    let wanted = format!("{scheme} ");
    let matches = if ignore_case {
        prefix.eq_ignore_ascii_case(&wanted)
    } else {
        prefix == wanted
    };
    matches.then(|| rest.trim())
}

/// A JSON answer, as `Results.Json` wrote it.
pub fn json(status: StatusCode, value: &Value) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_default();
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}

pub fn json_ok<T: serde::Serialize>(value: &T) -> Response {
    match serde_json::to_value(value) {
        Ok(v) => json(StatusCode::OK, &v),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

pub fn error(status: StatusCode, message: &str) -> Response {
    json(status, &serde_json::json!({ "error": message }))
}

pub fn status(status: StatusCode) -> Response {
    status.into_response()
}

/// Adds `Cache-Control: no-store`.
pub fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A request body bound as ASP.NET's minimal APIs bound a record parameter: an empty body is `None`
/// (a `400` when `required`), a body that is not JSON by content type is `415`, malformed JSON is `400`.
pub fn read_json_body(
    headers: &HeaderMap,
    body: &[u8],
    required: bool,
) -> Result<Option<Value>, StatusCode> {
    if body.is_empty() {
        return if required {
            Err(StatusCode::BAD_REQUEST)
        } else {
            Ok(None)
        };
    }
    let content_type = header_str(headers, &header::CONTENT_TYPE).to_ascii_lowercase();
    let media = content_type.split(';').next().unwrap_or("").trim();
    if media != "application/json" && !media.ends_with("+json") {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Null) if required => Err(StatusCode::BAD_REQUEST),
        Ok(Value::Null) => Ok(None),
        Ok(v @ Value::Object(_)) => Ok(Some(v)),
        _ => Err(StatusCode::BAD_REQUEST),
    }
}

/// A property of a bound record, matched case-insensitively as `JsonSerializerDefaults.Web` did.
#[must_use]
pub fn field<'a>(body: Option<&'a Value>, name: &str) -> Option<&'a Value> {
    body?
        .as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
        .filter(|v| !v.is_null())
}

/// A `string?` property: `Err` when it is there but not a string (the binder's 400).
pub fn str_field<'a>(body: Option<&'a Value>, name: &str) -> Result<Option<&'a str>, StatusCode> {
    match field(body, name) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(StatusCode::BAD_REQUEST),
    }
}

pub fn bool_field(body: Option<&Value>, name: &str) -> Result<Option<bool>, StatusCode> {
    match field(body, name) {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(StatusCode::BAD_REQUEST),
    }
}

pub fn i64_field(body: Option<&Value>, name: &str) -> Result<Option<i64>, StatusCode> {
    match field(body, name) {
        None => Ok(None),
        Some(v) => v.as_i64().map(Some).ok_or(StatusCode::BAD_REQUEST),
    }
}

/// The query string's first value per key, decoded (`+` is a space, as in ASP.NET).
#[must_use]
pub fn query_param(uri: &http::Uri, name: &str) -> Option<String> {
    let query = uri.query()?;
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.into_owned())
}

/// `bool?` from the query: absent is `None`, unparseable is the binder's 400.
pub fn query_bool(uri: &http::Uri, name: &str) -> Result<Option<bool>, StatusCode> {
    match query_param(uri, name) {
        None => Ok(None),
        Some(v) if v.trim().is_empty() => Ok(None),
        Some(v) => match v.trim().to_ascii_lowercase().as_str() {
            "true" => Ok(Some(true)),
            "false" => Ok(Some(false)),
            _ => Err(StatusCode::BAD_REQUEST),
        },
    }
}

pub fn query_i64(uri: &http::Uri, name: &str) -> Result<Option<i64>, StatusCode> {
    match query_param(uri, name) {
        None => Ok(None),
        Some(v) if v.trim().is_empty() => Ok(None),
        Some(v) => v
            .trim()
            .parse()
            .map(Some)
            .map_err(|_| StatusCode::BAD_REQUEST),
    }
}

/// An empty body with a status.
#[must_use]
pub fn empty(status: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = status;
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            if let (Ok(name), Ok(value)) =
                (header::HeaderName::try_from(*k), HeaderValue::from_str(v))
            {
                h.append(name, value);
            }
        }
        h
    }

    #[test]
    fn strict_needs_an_origin_naming_this_host() {
        assert!(is_same_origin(
            &headers(&[("origin", "https://app.example")]),
            "app.example"
        ));
        assert!(is_same_origin(
            &headers(&[("origin", "http://localhost:5299")]),
            "localhost"
        ));
        assert!(!is_same_origin(
            &headers(&[("origin", "null")]),
            "localhost"
        ));
        assert!(!is_same_origin(
            &headers(&[("origin", "https://evil.example")]),
            "localhost"
        ));
        assert!(!is_same_origin(&headers(&[]), "localhost"));
    }

    #[test]
    fn loose_lets_the_cast_receiver_and_direct_requests_through() {
        assert!(is_allowed_proxy_caller(&headers(&[]), "app.example"));
        assert!(is_allowed_proxy_caller(
            &headers(&[("referer", "https://www.gstatic.com/cv/x")]),
            "app.example"
        ));
        assert!(is_allowed_proxy_caller(
            &headers(&[("referer", "https://app.example/p")]),
            "app.example"
        ));
        assert!(!is_allowed_proxy_caller(
            &headers(&[("origin", "https://evil.example")]),
            "app.example"
        ));
        // Origin decides when present, even if Referer would pass.
        assert!(!is_allowed_proxy_caller(
            &headers(&[
                ("origin", "https://evil.example"),
                ("referer", "https://app.example/")
            ]),
            "app.example"
        ));
    }

    #[test]
    fn the_bandcamp_audio_check_has_no_cast_receiver() {
        assert!(is_same_site_or_direct(&headers(&[]), "app.example"));
        assert!(!is_same_site_or_direct(
            &headers(&[("referer", "https://www.gstatic.com/")]),
            "app.example"
        ));
    }

    #[test]
    fn host_header_loses_its_port() {
        let uri: http::Uri = "/x".parse().unwrap_or_default();
        assert_eq!(
            request_host(&headers(&[("host", "localhost:8080")]), &uri),
            "localhost"
        );
        assert_eq!(
            request_host(&headers(&[("host", "[::1]:8080")]), &uri),
            "[::1]"
        );
    }

    #[test]
    fn cookies_first_of_name_and_decoded() {
        let h = headers(&[("cookie", "a=1; drive_token=ya29%2Ex; drive_token=second")]);
        assert_eq!(cookie(&h, "drive_token").as_deref(), Some("ya29.x"));
        assert_eq!(cookie(&h, "missing"), None);
    }

    #[test]
    fn authorization_scheme_case() {
        let h = headers(&[("authorization", "bearer  tok ")]);
        assert_eq!(authorization(&h, "Bearer", false), None);
        assert_eq!(authorization(&h, "Bearer", true), Some("tok"));
    }

    #[test]
    fn rightmost_forwarded_for_wins() {
        let request = Request::builder()
            .header("x-forwarded-for", "1.1.1.1, 2.2.2.2")
            .body(())
            .unwrap_or_default();
        assert_eq!(client_ip(&request), "2.2.2.2");
    }
}
