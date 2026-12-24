//! The web build: files as they are, client routes fall back to `index.html` with
//! `Cache-Control: no-cache`, dx's content-hashed files are cached as immutable, and a missing
//! file is a 404, not the app.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::*;

fn dist() -> std::path::PathBuf {
    // One directory per test: the tests run in parallel and each removes its own when done.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("tgd-dist-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("index.html"), "<!doctype html>app").unwrap();
    std::fs::write(dir.join("app.js"), "console.log(1)").unwrap();
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(dir.join("assets/app-dxh5de299f4adc28b82.js"), "hashed").unwrap();
    dir
}

#[tokio::test]
async fn client_routes_get_index_html_uncached_and_missing_files_are_404() {
    let dir = dist();
    let host = host(&[("STATIC_DIR".into(), dir.display().to_string())]);

    let route = host
        .send(get("/discover/some-label").body(Body::empty()).unwrap())
        .await;
    assert_eq!(route.status(), StatusCode::OK);
    assert_eq!(route.headers()["cache-control"], "no-cache");
    assert_eq!(body_string(route).await, "<!doctype html>app");

    let root = host.send(get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(root.status(), StatusCode::OK);
    assert_eq!(root.headers()["cache-control"], "no-cache");
    let index = host
        .send(get("/index.html").body(Body::empty()).unwrap())
        .await;
    assert_eq!(index.status(), StatusCode::OK);
    assert_eq!(index.headers()["cache-control"], "no-cache");

    let file = host.send(get("/app.js").body(Body::empty()).unwrap()).await;
    assert_eq!(file.status(), StatusCode::OK);
    // A name that outlives a build must be revalidated: no immutable caching.
    assert!(file.headers().get("cache-control").is_none());
    assert_eq!(body_string(file).await, "console.log(1)");

    // dx's content-hashed output is cached for good.
    let hashed = host
        .send(
            get("/assets/app-dxh5de299f4adc28b82.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(hashed.status(), StatusCode::OK);
    assert_eq!(
        hashed.headers()["cache-control"],
        "public, max-age=31536000, immutable"
    );

    let missing = host
        .send(get("/missing.js").body(Body::empty()).unwrap())
        .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn privacy_is_its_own_page_not_the_spa_fallback() {
    let dir = dist();
    let host = host(&[("STATIC_DIR".into(), dir.display().to_string())]);
    let page = host
        .send(get("/privacy").body(Body::empty()).unwrap())
        .await;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    let body = body_string(page).await;
    assert!(body.contains("Privacy policy · Cloud Booth</title>"));
    assert!(body.contains("https://github.com/toini/cloud-booth/issues"));
    assert!(body.contains("drive.readonly"));
    assert!(!body.contains("<!doctype html>app"));
}

#[tokio::test]
async fn without_a_web_build_the_api_still_answers() {
    let host = host(&[("STATIC_DIR".into(), "/nonexistent/dist".into())]);
    let api = host
        .send(get("/api/auth/config").body(Body::empty()).unwrap())
        .await;
    assert_eq!(api.status(), StatusCode::OK);
    let page = host.send(get("/").body(Body::empty()).unwrap()).await;
    assert_eq!(page.status(), StatusCode::NOT_FOUND);
}
