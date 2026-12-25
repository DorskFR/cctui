//! Dollar cost of recorded token usage, priced from the account's own model
//! catalog, plus the parsing of what a Fireworks response reports about usage.
//!
//! Rates live on the provider row's catalog
//! (`price_{input,cached_input,output}_per_mtok`), so a price correction is a
//! data edit — nothing here hardcodes a model or a rate. A model with no catalog
//! entry (or no prices) contributes nothing: a budget must never be inflated by
//! a guess.

/// One request's token usage, already split into billed buckets. `input`
/// excludes `cached_input` — they are priced at different rates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: i64,
    pub cached_input: i64,
    pub output: i64,
}

impl TokenUsage {
    /// The buckets of stored counters. Catalogs have no rate for writing the
    /// cache, so written tokens are billed as the input they are.
    #[must_use]
    pub const fn recorded(input: i64, cache_creation: i64, cached_input: i64, output: i64) -> Self {
        Self { input: input.saturating_add(cache_creation), cached_input, output }
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.input == 0 && self.cached_input == 0 && self.output == 0
    }
}

/// Usage observed for one upstream response, with the provider's own message id
/// when it exposed one (the idempotency key for `session_token_usage`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedUsage {
    pub message_id: Option<String>,
    pub usage: TokenUsage,
}

/// Per-million-token USD rates for one catalog model.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ModelPrice {
    pub input: f64,
    pub cached_input: f64,
    pub output: f64,
}

/// Look up a model's rates in an account's catalog (the provider row's `models` JSONB).
///
/// Matches the full model id first, then the last path segment on either side, so
/// `accounts/fireworks/models/kimi-k3` and `kimi-k3` resolve to the same entry. `None` ⇒ unknown or
/// unpriced model.
#[must_use]
pub fn price_for_model(catalog: Option<&serde_json::Value>, model: &str) -> Option<ModelPrice> {
    let entries = catalog?.as_array()?;
    let want = model.trim();
    if want.is_empty() {
        return None;
    }
    let entry = entries
        .iter()
        .find(|e| e.get("model").and_then(serde_json::Value::as_str) == Some(want))
        .or_else(|| {
            entries.iter().find(|e| {
                e.get("model")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|m| tail(m).eq_ignore_ascii_case(tail(want)))
            })
        })?;
    let rate = |k: &str| entry.get(k).and_then(serde_json::Value::as_f64);
    let (input, cached_input, output) = (
        rate("price_input_per_mtok"),
        rate("price_cached_input_per_mtok"),
        rate("price_output_per_mtok"),
    );
    if input.is_none() && cached_input.is_none() && output.is_none() {
        return None;
    }
    Some(ModelPrice {
        input: input.unwrap_or_default(),
        cached_input: cached_input.unwrap_or_default(),
        output: output.unwrap_or_default(),
    })
}

/// Whether the catalog prices any model. Without prices no spend is counted.
#[must_use]
pub fn has_prices(catalog: Option<&serde_json::Value>) -> bool {
    let models = catalog.and_then(serde_json::Value::as_array);
    models.into_iter().flatten().any(|entry| {
        let model = entry.get("model").and_then(serde_json::Value::as_str);
        model.is_some_and(|m| price_for_model(catalog, m).is_some())
    })
}

fn tail(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

/// USD cost of one usage tally at the given rates.
#[must_use]
pub fn usage_cost_usd(u: &TokenUsage, p: &ModelPrice) -> f64 {
    (u.input as f64).mul_add(
        p.input,
        (u.cached_input as f64).mul_add(p.cached_input, u.output as f64 * p.output),
    ) / 1_000_000.0
}

/// Total USD for a set of per-model tallies. Rows whose model is unknown to the
/// catalog are skipped (see the module docs).
#[must_use]
pub fn tallies_cost_usd(
    catalog: Option<&serde_json::Value>,
    rows: &[(Option<String>, TokenUsage)],
) -> f64 {
    rows.iter()
        .filter_map(|(model, usage)| {
            let price = price_for_model(catalog, model.as_deref()?)?;
            Some(usage_cost_usd(usage, &price))
        })
        .sum()
}

/// Parse the usage a Fireworks response reports.
///
/// Handles both a plain JSON completion body and an SSE stream (the last `data:` frame carrying a
/// non-null `usage` wins — Fireworks puts the final tally on the terminal chunk).
///
/// The two response headers, when present, override the body's prompt/cached split: they are what
/// the provider actually meters. Returns `None` when neither source reports anything.
pub fn parse_fireworks_usage(
    body: &[u8],
    prompt_header: Option<&str>,
    cached_header: Option<&str>,
) -> Option<CapturedUsage> {
    let parsed = parse_body(body);
    let (mut prompt, mut cached, output) = parsed.as_ref().map_or((None, None, 0), |b| {
        (b.prompt_tokens, b.cached_tokens, b.completion_tokens.unwrap_or(0))
    });
    if let Some(n) = prompt_header.and_then(parse_count) {
        prompt = Some(n);
    }
    if let Some(n) = cached_header.and_then(parse_count) {
        cached = Some(n);
    }
    let prompt_total = prompt.unwrap_or(0);
    let cached_input = cached.unwrap_or(0).clamp(0, prompt_total.max(0));
    let usage = TokenUsage {
        input: (prompt_total - cached_input).max(0),
        cached_input,
        output: output.max(0),
    };
    if usage.is_empty() {
        return None;
    }
    Some(CapturedUsage { message_id: parsed.and_then(|b| b.id), usage })
}

/// Parse the `usageMetadata` a Gemini response reports.
///
/// Handles a `generateContent` JSON body and a `streamGenerateContent` stream, as `alt=sse` or as
/// one JSON array: every chunk carries the cumulative tally, the last chunk with one wins.
///
/// `cachedContentTokenCount` is the cached share of `promptTokenCount`; `thoughtsTokenCount` is
/// billed as output on top of `candidatesTokenCount`. Returns `None` when nothing was reported.
pub fn parse_gemini_usage(body: &[u8]) -> Option<CapturedUsage> {
    let has_tally = |v: &serde_json::Value| v.get("usageMetadata").is_some();
    let chunk = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| match v {
            serde_json::Value::Array(chunks) => chunks.into_iter().rfind(has_tally),
            chunk => Some(chunk).filter(has_tally),
        })
        .or_else(|| {
            let text = std::str::from_utf8(body).ok()?;
            text.lines()
                .filter_map(|line| line.strip_prefix("data:"))
                .filter_map(|payload| {
                    serde_json::from_str::<serde_json::Value>(payload.trim()).ok()
                })
                .rfind(has_tally)
        })?;
    let meta = chunk.get("usageMetadata")?;
    let num = |k: &str| meta.get(k).and_then(serde_json::Value::as_i64).unwrap_or(0).max(0);
    let prompt = num("promptTokenCount") + num("toolUsePromptTokenCount");
    let cached_input = num("cachedContentTokenCount").min(prompt);
    let usage = TokenUsage {
        input: prompt - cached_input,
        cached_input,
        output: num("candidatesTokenCount") + num("thoughtsTokenCount"),
    };
    if usage.is_empty() {
        return None;
    }
    let message_id = chunk.get("responseId").and_then(serde_json::Value::as_str).map(str::to_owned);
    Some(CapturedUsage { message_id, usage })
}

fn parse_count(s: &str) -> Option<i64> {
    s.trim().parse::<i64>().ok().filter(|n| *n >= 0)
}

struct BodyUsage {
    id: Option<String>,
    prompt_tokens: Option<i64>,
    cached_tokens: Option<i64>,
    completion_tokens: Option<i64>,
}

fn parse_body(body: &[u8]) -> Option<BodyUsage> {
    if let Some(v) = serde_json::from_slice::<serde_json::Value>(body).ok().as_ref()
        && let Some(u) = body_usage(v)
    {
        return Some(u);
    }
    let text = std::str::from_utf8(body).ok()?;
    let mut last = None;
    for line in text.lines() {
        let Some(payload) = line.strip_prefix("data:").map(str::trim) else { continue };
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) else { continue };
        if let Some(u) = body_usage(&v) {
            last = Some(u);
        }
    }
    last
}

/// One JSON object → its usage, if it carries a non-null `usage` block.
fn body_usage(v: &serde_json::Value) -> Option<BodyUsage> {
    let usage = v.get("usage").filter(|u| !u.is_null())?;
    let num = |k: &str| usage.get(k).and_then(serde_json::Value::as_i64);
    let cached = usage
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(serde_json::Value::as_i64);
    let prompt = num("prompt_tokens");
    let completion = num("completion_tokens");
    if prompt.is_none() && completion.is_none() {
        return None;
    }
    Some(BodyUsage {
        id: v.get("id").and_then(serde_json::Value::as_str).map(str::to_owned),
        prompt_tokens: prompt,
        cached_tokens: cached,
        completion_tokens: completion,
    })
}

#[cfg(test)]
mod every_case;
