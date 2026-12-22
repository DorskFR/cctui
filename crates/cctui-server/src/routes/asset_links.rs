use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use crate::state::AppState;

/// `GET /.well-known/assetlinks.json`, read by Android without a login. 404 unless
/// `CCTUI_ANDROID_APPS` names an app.
pub async fn asset_links(State(state): State<AppState>) -> Response {
    let apps = &state.config.android_apps;
    if apps.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(cctui_server_kernel::android_apps::asset_links(apps)).into_response()
}
