//! What of the matching rules fits one launch, and who hears about the rest.

use axum::http::StatusCode;
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    ContextItem, ContextItemSpec, ContextMatch, ContextReach, MAX_RULES_PER_LAUNCH, SpawnScope,
    attached_ref, list_every_owner, list_for_user, list_shared_rules, scope_matches, shown_title,
};
use crate::error::AppError;
use cctui_proto::api::context::{AttachedContextRef, RuleOverflow};

/// Names one notice spells out; the rest is a count.
const MAX_NAMED: usize = 40;

/// The matching rules of one launch, marked ones first.
#[derive(Debug, Clone, Default)]
pub struct Fit {
    pub kept: Vec<ContextItem>,
    pub dropped: Vec<ContextItem>,
}

fn bytes(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn size(rules: &[ContextItem]) -> usize {
    rules.iter().map(|r| r.body.len()).sum()
}

impl Fit {
    #[must_use]
    pub fn total_bytes(&self) -> u32 {
        bytes(size(&self.kept) + size(&self.dropped))
    }

    #[must_use]
    pub fn dropped_refs(&self) -> Vec<AttachedContextRef> {
        self.dropped.iter().map(attached_ref).collect()
    }

    /// Only the rules marked for delivery, for a session that skips the others.
    #[must_use]
    pub fn marked(self) -> Self {
        let only = |rules: Vec<ContextItem>| rules.into_iter().filter(|r| r.must_deliver).collect();
        Self { kept: only(self.kept), dropped: only(self.dropped) }
    }

    /// The entry that tells the session what it did not get. It rides as a
    /// rule, so a daemon of any version shows it.
    #[must_use]
    pub fn notice(&self) -> Option<ContextItem> {
        let first = self.dropped.first()?;
        Some(ContextItem {
            id: Uuid::nil(),
            name: "rules-left-out".to_owned(),
            title: "Rules left out of this session".to_owned(),
            body: format!(
                "These standing rules apply here too but did not fit ({} of at most \
                 {MAX_RULES_PER_LAUNCH} bytes). Read each one with \
                 `mcp__cctui__CctuiContext` (action `show`, kind `rule`, its name) before you act \
                 on what it covers: {}.",
                self.total_bytes(),
                named(&self.dropped),
            ),
            ..first.clone()
        })
    }
}

fn named(rules: &[ContextItem]) -> String {
    let mut out =
        rules.iter().take(MAX_NAMED).map(|r| r.name.as_str()).collect::<Vec<_>>().join(", ");
    if rules.len() > MAX_NAMED {
        out = format!("{out} and {} more", rules.len() - MAX_NAMED);
    }
    out
}

/// Every enabled rule whose filter matches, up to the cap.
///
/// The marked ones come first, then the others, each in title order. The first
/// one that would cross the cap and everything after it is dropped, so the cut
/// is the same on every launch.
#[must_use]
pub fn fit<'a>(items: impl IntoIterator<Item = &'a ContextItem>, scope: &SpawnScope) -> Fit {
    let mut rules: Vec<ContextItem> = items
        .into_iter()
        .filter(|i| i.kind == "rule" && scope_matches(i, scope))
        .cloned()
        .collect();
    rules.sort_by_cached_key(|r| {
        (!r.must_deliver, shown_title(r).to_lowercase(), r.name.clone(), r.id)
    });
    let mut used = 0;
    let cut = rules.iter().position(|r| {
        used += r.body.len();
        used > MAX_RULES_PER_LAUNCH
    });
    let dropped = cut.map(|at| rules.split_off(at)).unwrap_or_default();
    Fit { kept: rules, dropped }
}

struct Place {
    id: String,
    owner: Uuid,
    name: String,
}

/// The launches a rule can meet: the machines in its reach, each at every
/// folder and harness some rule names.
fn scopes<'a>(
    rule: &'a ContextItem,
    rules: &'a [ContextItem],
    place: &'a Place,
) -> impl Iterator<Item = SpawnScope> + 'a {
    let distinct = |pick: fn(&ContextMatch) -> &Vec<String>, base: Option<&str>| {
        let mut out: Vec<Option<String>> = rules
            .iter()
            .chain([rule])
            .flat_map(|r| pick(&r.match_).iter().cloned().map(Some))
            .chain([base.map(str::to_owned)])
            .collect();
        out.sort();
        out.dedup();
        out
    };
    let adapters = distinct(|m| &m.adapters, Some(cctui_proto::harness::HARNESS_CLAUDE_CODE));
    distinct(|m| &m.paths, None).into_iter().flat_map(move |dir| {
        adapters.clone().into_iter().map(move |adapter| SpawnScope {
            machine_id: Some(place.id.clone()),
            working_dir: dir.clone(),
            label_ids: rule.match_.labels.clone(),
            adapter,
            machine_owner: Some(place.owner),
            dispatch: None,
        })
    })
}

/// The worst launch `rule` takes part in, over the cap or not.
fn worst(rule: &ContextItem, rules: &[ContextItem], place: &Place) -> Option<(Fit, SpawnScope)> {
    scopes(rule, rules, place)
        .filter(|s| scope_matches(rule, s))
        .map(|s| (fit(rules, &s), s))
        .max_by_key(|(f, _)| f.total_bytes())
}

/// What a check of a rule about to be saved found.
#[derive(Debug, Default)]
pub struct Check {
    pub overflow: Option<RuleOverflow>,
    /// The marked rules alone are past the cap on some launch.
    pub marked_too_big: bool,
}

/// Where `rule`, as given, pushes a launch over the cap. Dispatched workers are
/// not looked at: what they carry depends on the dispatch.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn check(pool: &PgPool, rule: &ContextItem) -> Result<Check, sqlx::Error> {
    if rule.kind != "rule" || !rule.enabled {
        return Ok(Check::default());
    }
    let wide = rule.match_.reach == ContextReach::AllUsers;
    let places: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT id, user_id, coalesce(display_name, name) FROM machines \
         WHERE ($2 OR user_id = $1) AND deleted_at IS NULL ORDER BY user_id, id",
    )
    .bind(rule.user_id)
    .bind(wide)
    .fetch_all(pool)
    .await?;
    let shared = list_shared_rules(pool, rule.user_id).await?;
    let own = if wide {
        list_every_owner(pool).await?
    } else {
        list_for_user(pool, rule.user_id).await?
    };
    let mut out = Check::default();
    let mut most = 0;
    let mut rules: Vec<ContextItem> = Vec::new();
    let mut of = None;
    for (id, owner, name) in places {
        if of != Some(owner) {
            of = Some(owner);
            rules = own
                .iter()
                .filter(|i| i.user_id == owner && i.id != rule.id && i.kind == "rule")
                .chain(shared.iter().filter(|i| i.user_id != owner && i.id != rule.id))
                .chain([rule])
                .cloned()
                .collect();
        }
        let place = Place { id: id.to_string(), owner, name };
        let Some((fit, scope)) = worst(rule, &rules, &place) else { continue };
        out.marked_too_big |= fit.dropped.iter().any(|r| r.must_deliver);
        if !fit.dropped.is_empty() && fit.total_bytes() > most {
            most = fit.total_bytes();
            out.overflow = Some(RuleOverflow {
                machine: Some(place.name),
                path: scope.working_dir,
                total_bytes: most,
                max_bytes: bytes(MAX_RULES_PER_LAUNCH),
                dropped: fit.dropped.into_iter().map(|r| r.name).collect(),
            });
        }
    }
    Ok(out)
}

/// `owner`'s item as `spec` would leave it, to [`check`] before it is written.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
pub async fn as_saved(
    pool: &PgPool,
    owner: Uuid,
    before: Option<&ContextItem>,
    spec: &ContextItemSpec,
) -> Result<ContextItem, sqlx::Error> {
    let group_machines: Vec<String> = if spec.match_.groups.is_empty() {
        Vec::new()
    } else {
        sqlx::query_scalar(
            "SELECT DISTINCT m::text FROM machine_groups g \
             CROSS JOIN LATERAL unnest(g.machine_ids) AS m \
             WHERE g.user_id = $1 AND g.id::text = ANY($2)",
        )
        .bind(owner)
        .bind(&spec.match_.groups)
        .fetch_all(pool)
        .await?
    };
    let now = chrono::Utc::now();
    Ok(ContextItem {
        id: before.map_or_else(Uuid::nil, |b| b.id),
        user_id: owner,
        kind: spec.kind.clone(),
        name: spec.name.clone(),
        title: spec.title.clone(),
        body: spec.body.clone(),
        scope: spec.scope.clone(),
        scope_ref: spec.scope_ref.clone(),
        match_: ContextMatch { group_machines, ..spec.match_.clone() },
        tags: spec.tags.clone(),
        enabled: spec.enabled,
        must_deliver: spec.must_deliver.unwrap_or_else(|| before.is_some_and(|b| b.must_deliver)),
        version: before.map_or(1, |b| b.version),
        pending: None,
        created_by_session: None,
        updated_by_session: None,
        created_at: now,
        updated_at: now,
    })
}

/// The overflow a save of `spec` causes, or a refusal when the marked rules
/// alone no longer fit.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %owner))]
pub async fn admit(
    pool: &PgPool,
    owner: Uuid,
    before: Option<&ContextItem>,
    spec: &ContextItemSpec,
) -> Result<Option<RuleOverflow>, AppError> {
    let next = as_saved(pool, owner, before, spec).await?;
    let found = check(pool, &next).await?;
    if next.must_deliver && found.marked_too_big {
        return Err(AppError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "the rules marked \"always deliver\" alone would pass {MAX_RULES_PER_LAUNCH} \
                 bytes{}: shorten one or take a mark off",
                found.overflow.as_ref().map(place_of).unwrap_or_default()
            ),
        ));
    }
    Ok(found.overflow)
}

fn place_of(o: &RuleOverflow) -> String {
    match (o.machine.as_deref(), o.path.as_deref()) {
        (Some(m), Some(p)) => format!(" on {m} in {p}"),
        (Some(m), None) => format!(" on {m}"),
        (None, Some(p)) => format!(" in {p}"),
        (None, None) => String::new(),
    }
}

/// The overflow in one sentence, for an agent that saved the rule.
#[must_use]
pub fn warning(o: &RuleOverflow) -> String {
    format!(
        "with this rule{} the rules add up to {} of {} bytes, so sessions there start without: {}",
        place_of(o),
        o.total_bytes,
        o.max_bytes,
        o.dropped.join(", ")
    )
}

#[cfg(test)]
#[path = "cap_tests.rs"]
mod tests;
