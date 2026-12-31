//! `GET /api/v1/models/{harness}` — the model and effort lists a picker for
//! that harness should offer.
//!
//! Codex and the ACP agents are catalog-driven, so an optional `machine_id`
//! narrows the catalog to the one that machine reports; claude answers from
//! the static lists. There is no allowlist — the picker also accepts free text.

use axum::Json;
use axum::extract::{Path, Query, State};
use cctui_proto::harness_models::{HarnessModels, harness_models};
use serde::Deserialize;
use uuid::Uuid;

use crate::context::SessionsContext;
use crate::error::AppError;
use crate::routes::codex_models::effective_catalog;

#[derive(Debug, Deserialize)]
pub struct ModelsQuery {
    #[serde(default)]
    pub machine_id: Option<String>,
    /// The already-selected model, so `efforts` are the ones it supports.
    #[serde(default)]
    pub model: Option<String>,
}

#[allow(clippy::unused_async)]
#[tracing::instrument(target = "otel", skip_all)]
pub async fn get_harness_models<S: SessionsContext>(
    State(state): State<S>,
    Path(harness): Path<String>,
    Query(query): Query<ModelsQuery>,
) -> Result<Json<HarnessModels>, AppError> {
    let machine = match query.machine_id.as_deref().filter(|m| !m.is_empty()) {
        Some(raw) => Some(
            Uuid::parse_str(raw).map_err(|_| AppError::bad_request("machine_id must be a uuid"))?,
        ),
        None => None,
    };
    Ok(Json(listed(&state, &harness, machine, query.model.as_deref().unwrap_or_default())))
}

/// What a picker for `harness` offers, as `machine` knows it.
pub fn listed<S: SessionsContext>(
    state: &S,
    harness: &str,
    machine: Option<Uuid>,
    model: &str,
) -> HarnessModels {
    let catalog = if harness == "codex" {
        Some(effective_catalog(state, machine))
    } else {
        crate::routes::harness_catalogs::effective(harness, machine)
    };
    harness_models(harness, catalog.as_ref(), model)
}
