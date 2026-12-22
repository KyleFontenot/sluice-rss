//! Optional static web app served at `/` (`SLUICE_WEB_DIR`).
//!
//! Serves a built single-page app, such as a reader's static build, from the
//! same address as the API, so a browser needs no separate host. Unknown paths
//! fall back to `index.html` for client-side routing, except under the API
//! prefixes, which keep answering 404 so API clients never get HTML.

use std::path::Path;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

/// Paths that belong to the APIs and must never fall back to the web app.
const API_PREFIXES: [&str; 5] = ["/api/", "/v1/", "/reader/", "/accounts/", "/healthz"];

/// Adds the web app in `dir` as the fallback of `app`.
pub fn with_web_app(app: Router, dir: &Path) -> Router {
    let files = ServeDir::new(dir);
    let routes = ServeDir::new(dir)
        .append_index_html_on_directories(true)
        .fallback(ServeFile::new(dir.join("index.html")));
    app.fallback(move |req: Request| {
        let (files, routes) = (files.clone(), routes.clone());
        async move { serve_web(files, routes, req).await }
    })
}

async fn serve_web(files: ServeDir, routes: ServeDir<ServeFile>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if API_PREFIXES.iter().any(|p| path.starts_with(p)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(req.method().as_str(), "GET" | "HEAD") {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    // A path naming a file (`/_app/x.js`) is that file or a 404, so a page
    // left open across an update never gets HTML in place of a script.
    // Anything else is a client-side route and gets the app.
    let is_file = path
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains('.'));
    let result = if is_file {
        files.oneshot(req).await.map(IntoResponse::into_response)
    } else {
        routes.oneshot(req).await.map(IntoResponse::into_response)
    };
    let mut res = match result {
        Ok(res) => res,
        Err(never) => match never {},
    };
    let h = res.headers_mut();
    // Hashed build assets never change; everything else (index.html above
    // all) must be revalidated so a new build is picked up at once.
    let cache = if path.starts_with("/_app/immutable/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::routing::get;

    async fn get_path(app: &Router, path: &str) -> (StatusCode, String, Option<String>) {
        let res = app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let cache = res
            .headers()
            .get(header::CACHE_CONTROL)
            .map(|v| v.to_str().unwrap().to_owned());
        let body = to_bytes(res.into_body(), 1 << 20).await.unwrap();
        (status, String::from_utf8_lossy(&body).into_owned(), cache)
    }

    #[tokio::test]
    async fn serves_files_falls_back_to_index_and_leaves_apis_alone() {
        let dir = std::env::temp_dir().join(format!("sluice-web-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("_app/immutable")).unwrap();
        std::fs::write(dir.join("index.html"), "<!doctype html>app").unwrap();
        std::fs::write(dir.join("_app/immutable/x.js"), "js").unwrap();
        std::fs::write(dir.join("robots.txt"), "robots").unwrap();

        let api = Router::new().route("/api/v1/me", get(|| async { "me" }));
        let app = with_web_app(api, &dir);

        assert_eq!(get_path(&app, "/api/v1/me").await.1, "me");
        let (s, body, cache) = get_path(&app, "/").await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "<!doctype html>app"));
        assert_eq!(cache.as_deref(), Some("no-cache"));
        // Client-side routes get the app.
        let (s, body, _) = get_path(&app, "/entry/12").await;
        assert_eq!((s, body.as_str()), (StatusCode::OK, "<!doctype html>app"));
        assert_eq!(get_path(&app, "/robots.txt").await.1, "robots");
        // A missing asset is a 404, not the app.
        assert_eq!(
            get_path(&app, "/_app/immutable/gone.js").await.0,
            StatusCode::NOT_FOUND
        );
        let (_, body, cache) = get_path(&app, "/_app/immutable/x.js").await;
        assert_eq!(body, "js");
        assert!(cache.unwrap().contains("immutable"));
        // Unknown API paths stay 404 instead of returning HTML.
        for p in [
            "/api/v1/nope",
            "/v1/feeds/x",
            "/reader/api/0/x",
            "/accounts/x",
        ] {
            assert_eq!(get_path(&app, p).await.0, StatusCode::NOT_FOUND, "{p}");
        }
        // Path traversal cannot leave the folder.
        let (_, body, _) = get_path(&app, "/../../etc/passwd").await;
        assert!(!body.contains("root:"));

        std::fs::remove_dir_all(&dir).ok();
    }
}
