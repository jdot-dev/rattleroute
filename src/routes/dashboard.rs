//! Same-origin static operator dashboard. No data, secrets, remote assets, or write endpoints.
use axum::{
    http::header,
    response::{IntoResponse, Response},
    routing::get,
    Router,
};

const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'; object-src 'none'";

fn asset(mime: &'static str, content: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, mime),
            (header::CACHE_CONTROL, "no-store"),
            (header::CONTENT_SECURITY_POLICY, POLICY),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        content,
    )
        .into_response()
}

pub(super) fn routes() -> Router {
    Router::new()
        .route("/dashboard", get(index))
        .route("/dashboard/", get(index))
        .route("/dashboard/assets/dashboard.css", get(styles))
        .route("/dashboard/assets/dashboard.js", get(script))
        .route("/dashboard/assets/route-editor.js", get(editor_script))
        .route("/dashboard/assets/route-editor.css", get(editor_styles))
}

async fn index() -> Response {
    asset(
        "text/html; charset=utf-8",
        include_str!("../../web/dashboard/index.html"),
    )
}
async fn styles() -> Response {
    asset(
        "text/css; charset=utf-8",
        include_str!("../../web/dashboard/dashboard.css"),
    )
}
async fn script() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../../web/dashboard/dashboard.js"),
    )
}

async fn editor_script() -> Response {
    asset(
        "text/javascript; charset=utf-8",
        include_str!("../../web/shared/route_editor.js"),
    )
}

async fn editor_styles() -> Response {
    asset(
        "text/css; charset=utf-8",
        include_str!("../../web/shared/route_editor.css"),
    )
}
