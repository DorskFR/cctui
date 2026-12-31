//! Model and effort option lists per harness.
//!
//! There is no allowlist: these strings pass through verbatim and every picker
//! also accepts a free-text id. The lists exist so both clients offer the same
//! set, derived from the same catalog.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

use crate::codex_catalog::CodexModelCatalog;

/// Why a model is annotated in the picker. The client words it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelHint {
    /// The catalog view in use is older than the model needs, so it cannot be
    /// offered yet.
    Gated { version: String, current: String },
    /// The model needs a newer client than the one the catalog was read under,
    /// but the version in use is unknown.
    NeedsVersion { version: String },
}

/// One entry of a model picker.
///
/// `v` is the wire value; the empty string means "leave the harness its own
/// default".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ModelOption {
    pub v: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub hint: Option<ModelHint>,
    #[serde(default)]
    pub disabled: bool,
}

impl ModelOption {
    fn plain(v: &str, label: &str) -> Self {
        Self { v: v.to_owned(), label: label.to_owned(), hint: None, disabled: false }
    }
}

/// Body of `GET /api/v1/models/{harness}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct HarnessModels {
    pub harness: String,
    pub models: Vec<ModelOption>,
    /// Effort levels, `""` (the harness default) first. Empty when the harness
    /// has no effort dial.
    pub efforts: Vec<String>,
}

/// Body of `GET /api/v1/client/models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct ClientModels {
    pub models: Vec<ModelOption>,
    /// The key's profile names a model: that one alone, and no choice.
    pub fixed: bool,
}

fn default_option() -> ModelOption {
    ModelOption::plain("", "Default")
}

/// Offline fallback for codex, used only when no catalog is known.
///
/// No model slug is listed on purpose: the server fetches the catalog per
/// account, and free text covers a model no catalog has reached yet.
#[must_use]
pub fn codex_models() -> Vec<ModelOption> {
    vec![default_option()]
}

#[must_use]
pub fn codex_efforts() -> Vec<String> {
    ["", "low", "medium", "high", "xhigh", "max", "ultra"].map(String::from).to_vec()
}

#[must_use]
pub fn claude_models() -> Vec<ModelOption> {
    vec![
        default_option(),
        ModelOption::plain("haiku", "Haiku"),
        ModelOption::plain("sonnet", "Sonnet"),
        ModelOption::plain("opus", "Opus"),
        ModelOption::plain("fable", "Fable"),
    ]
}

#[must_use]
pub fn claude_efforts() -> Vec<String> {
    ["", "low", "medium", "high", "xhigh", "max"].map(String::from).to_vec()
}

/// Numeric semver compare, prerelease and build metadata ignored.
///
/// Unparseable input compares equal, so an odd version never disables a model.
#[must_use]
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn parts(v: &str) -> Option<Vec<u64>> {
        v.split(['-', '+']).next().unwrap_or_default().split('.').map(|n| n.parse().ok()).collect()
    }
    let (Some(x), Some(y)) = (parts(a), parts(b)) else {
        return Ordering::Equal;
    };
    for i in 0..x.len().max(y.len()) {
        let ord = x.get(i).copied().unwrap_or(0).cmp(&y.get(i).copied().unwrap_or(0));
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Options from a live catalog.
///
/// Hidden models are dropped and superseded ones suffixed, `Default` first. An
/// empty or absent catalog falls back to [`codex_models`].
#[must_use]
pub fn codex_models_for(catalog: Option<&CodexModelCatalog>) -> Vec<ModelOption> {
    let Some(catalog) = catalog.filter(|c| !c.models.is_empty()) else {
        return codex_models();
    };
    let current = catalog.client_version.clone().unwrap_or_default();
    let mut options = vec![default_option()];
    for model in &catalog.models {
        if model.hidden {
            continue;
        }
        let label = if model.upgrade.is_some() {
            format!("{} (superseded)", model.display_name)
        } else {
            model.display_name.clone()
        };
        let min = model.minimal_client_version.clone().unwrap_or_default();
        if min.is_empty() {
            options.push(ModelOption::plain(&model.id, &label));
            continue;
        }
        let gated = !current.is_empty() && compare_versions(&min, &current).is_gt();
        let hint = if gated {
            ModelHint::Gated { version: min, current: current.clone() }
        } else {
            ModelHint::NeedsVersion { version: min }
        };
        options.push(ModelOption { v: model.id.clone(), label, hint: Some(hint), disabled: gated });
    }
    options
}

/// Effort levels a model supports, `""` first.
///
/// An unknown model or an empty catalog falls back to the full static list.
#[must_use]
pub fn codex_efforts_for(catalog: Option<&CodexModelCatalog>, model_id: &str) -> Vec<String> {
    let Some(catalog) = catalog.filter(|c| !c.models.is_empty()) else {
        return codex_efforts();
    };
    let model = if model_id.is_empty() {
        catalog.models.iter().find(|m| m.is_default)
    } else {
        catalog.models.iter().find(|m| m.id == model_id)
    };
    let supported = model.map(|m| m.supported_efforts.clone()).unwrap_or_default();
    if supported.is_empty() {
        return codex_efforts();
    }
    std::iter::once(String::new()).chain(supported).collect()
}

/// Keeps a value the list does not know — a free-text id, or one remembered
/// from a spawn the catalog has since dropped — selectable by listing it.
#[must_use]
pub fn with_current_model(mut options: Vec<ModelOption>, current: &str) -> Vec<ModelOption> {
    if current.is_empty() || options.iter().any(|o| o.v == current) {
        return options;
    }
    options.push(ModelOption::plain(current, current));
    options
}

/// Effort levels from a reported catalog alone, `""` first; empty when the
/// catalog names none for the model. For harnesses with no static list.
#[must_use]
pub fn catalog_efforts_for(catalog: &CodexModelCatalog, model_id: &str) -> Vec<String> {
    let model = if model_id.is_empty() {
        catalog.models.iter().find(|m| m.is_default).or_else(|| catalog.models.first())
    } else {
        catalog.models.iter().find(|m| m.id == model_id)
    };
    let supported = model.map(|m| m.supported_efforts.clone()).unwrap_or_default();
    if supported.is_empty() {
        return Vec::new();
    }
    std::iter::once(String::new()).chain(supported).collect()
}

/// The lists for one harness.
///
/// `model` is the id already selected, so `efforts` are the ones it supports.
/// A harness other than the three native ones is catalog-driven when a
/// daemon reported one (an ACP agent's config options or legacy `models`).
/// Without one its models are unknown: only its own default is offered, and
/// the picker takes any other as free text.
#[must_use]
pub fn harness_models(
    harness: &str,
    catalog: Option<&CodexModelCatalog>,
    model: &str,
) -> HarnessModels {
    let (models, efforts) = match (harness, catalog) {
        ("codex", _) => (codex_models_for(catalog), codex_efforts_for(catalog, model)),
        ("claude-code", _) => (claude_models(), claude_efforts()),
        ("opencode", _) | (_, None) => (vec![default_option()], Vec::new()),
        (_, Some(reported)) => (codex_models_for(catalog), catalog_efforts_for(reported, model)),
    };
    HarnessModels { harness: harness.to_owned(), models, efforts }
}

#[cfg(test)]
mod every_case;
