//! Standalone read-only app shell for named-route listeners. All operator data
//! remains behind the same existing API guard; these are only static assets.
use axum::{
    body::Body,
    http::{header, HeaderValue},
    response::Response,
    routing::get,
    Router,
};

fn asset(body: &'static [u8], mime: &'static str) -> Response {
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'; object-src 'none'",
        ),
    );
    response
}

async fn index() -> Response {
    asset(
        include_bytes!("../../web/app/index.html"),
        "text/html; charset=utf-8",
    )
}
async fn js() -> Response {
    asset(
        include_bytes!("../../web/app/app.js"),
        "text/javascript; charset=utf-8",
    )
}
async fn css() -> Response {
    asset(
        include_bytes!("../../web/app/app.css"),
        "text/css; charset=utf-8",
    )
}
async fn manifest() -> Response {
    asset(
        include_bytes!("../../web/app/manifest.webmanifest"),
        "application/manifest+json",
    )
}
async fn icon() -> Response {
    asset(include_bytes!("../../web/app/icon.svg"), "image/svg+xml")
}
async fn icon192() -> Response {
    asset(include_bytes!("../../web/app/icon-192.png"), "image/png")
}
async fn icon512() -> Response {
    asset(include_bytes!("../../web/app/icon-512.png"), "image/png")
}

pub(super) fn routes() -> Router {
    Router::new()
        .route("/app", get(index))
        .route("/app/", get(index))
        .route("/app/app.js", get(js))
        .route("/app/app.css", get(css))
        .route("/app/manifest.webmanifest", get(manifest))
        .route("/app/icon.svg", get(icon))
        .route("/app/icon-192.png", get(icon192))
        .route("/app/icon-512.png", get(icon512))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use tokio::net::TcpListener;
    #[tokio::test]
    async fn app_assets_are_scoped_and_non_caching() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move { axum::serve(listener, routes()).await.unwrap() });
        let client = crate::client(false).unwrap();
        let manifest = client
            .get(format!("{url}/app/manifest.webmanifest"))
            .send()
            .await
            .unwrap();
        assert_eq!(manifest.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            manifest.headers()[header::CONTENT_TYPE],
            "application/manifest+json"
        );
        let body: Value = manifest.json().await.unwrap();
        assert_eq!(body["scope"], "/app/");
        assert_eq!(body["start_url"], "/app/");
        assert_eq!(body["display"], "standalone");
        for (path, kind) in [
            ("/app", "text/html; charset=utf-8"),
            ("/app/", "text/html; charset=utf-8"),
            ("/app/app.css", "text/css; charset=utf-8"),
            ("/app/app.js", "text/javascript; charset=utf-8"),
            ("/app/icon.svg", "image/svg+xml"),
            ("/app/icon-192.png", "image/png"),
            ("/app/icon-512.png", "image/png"),
        ] {
            let reply = client.get(format!("{url}{path}")).send().await.unwrap();
            assert!(reply.status().is_success(), "{path}");
            assert_eq!(reply.headers()[header::CONTENT_TYPE], kind);
            assert_eq!(reply.headers()[header::CACHE_CONTROL], "no-store");
            assert_eq!(reply.headers()["x-frame-options"], "DENY");
            assert!(reply.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'"));
        }
        // Static assets cannot proxy the operator API or invoke an upstream.
        assert_eq!(
            client
                .get(format!("{url}/v1/routes"))
                .send()
                .await
                .unwrap()
                .status(),
            axum::http::StatusCode::NOT_FOUND
        );
        assert_eq!(
            client
                .post(format!("{url}/app"))
                .send()
                .await
                .unwrap()
                .status(),
            axum::http::StatusCode::METHOD_NOT_ALLOWED
        );
        handle.abort();
    }
}
