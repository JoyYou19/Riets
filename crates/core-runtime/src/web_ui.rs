//! The web interface, built into the program from `web-ui/dist`.

use axum::{
    http::{StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

#[derive(rust_embed::Embed)]
#[folder = "../../web-ui/dist/"]
struct Assets;

/// Unknown paths get `index.html`, because the interface does its own routing.
pub(crate) async fn serve(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(file) = Assets::get(path).or_else(|| Assets::get("index.html")) else {
        return (StatusCode::NOT_FOUND, "this build has no web interface").into_response();
    };
    let mime = file.metadata.mimetype().to_owned();
    let headers = [
        (header::CONTENT_TYPE, mime),
        (header::X_FRAME_OPTIONS, "DENY".to_owned()),
    ];
    (headers, file.data).into_response()
}
