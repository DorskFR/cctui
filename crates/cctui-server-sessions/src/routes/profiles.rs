//! `/api/v1/profiles` — per-user spawn profiles: a named harness / account /
//! model / effort / permission-mode kit the spawn panel applies in one click.
//!
//! Profiles only shape the *next* spawn; deleting one never touches a session.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use sqlx::PgPool;
use uuid::Uuid;

pub use cctui_proto::api::profiles::{
    CreateProfileRequest, ProfileSpec, ReorderProfilesRequest, SessionProfile, UpdateProfileRequest,
};

use cctui_proto::api::auto_followup::AutoFollowupOverride;
use cctui_proto::api::profiles::AutoModeRules;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;

const COLS: &str = "id, user_id, name, harness, account_id, pool_id, no_account, model_alias, \
                    effort, permission_mode, service_tier, context_items, auto_followup, \
                    auto_mode, sort_order, created_at, updated_at";

#[derive(sqlx::FromRow)]
struct ProfileRow {
    #[sqlx(flatten)]
    profile: SessionProfile,
    auto_followup: Option<sqlx::types::Json<AutoFollowupOverride>>,
    auto_mode: Option<sqlx::types::Json<AutoModeRules>>,
}

impl From<ProfileRow> for SessionProfile {
    fn from(row: ProfileRow) -> Self {
        Self {
            auto_followup: row.auto_followup.map(|j| j.0),
            auto_mode: row.auto_mode.map(|j| j.0),
            ..row.profile
        }
    }
}

fn stored_override(spec: &ProfileSpec) -> Option<sqlx::types::Json<AutoFollowupOverride>> {
    spec.auto_followup.filter(|o| !o.is_empty()).map(sqlx::types::Json)
}

fn db_err(e: sqlx::Error) -> AppError {
    AppError::or_conflict(e, "a profile with that name already exists")
}

fn clean_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(AppError::bad_request("profile name is required"));
    }
    if name.chars().count() > 64 {
        return Err(AppError::bad_request("profile name is too long (max 64)"));
    }
    Ok(name.to_string())
}

/// Trim the knobs, drop empty ones, and reject values outside the vocabulary
/// the spawn path understands.
fn clean_spec(spec: ProfileSpec) -> Result<ProfileSpec, AppError> {
    let harness = spec.harness.trim().to_string();
    let Some(descriptor) = cctui_proto::adapter::harness(&harness) else {
        return Err(AppError::bad_request("unknown harness"));
    };
    let opt = |v: Option<String>| v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let permission_mode = opt(spec.permission_mode);
    if let Some(mode) = &permission_mode
        && !serde_json::from_value::<cctui_proto::adapter::PermissionMode>(
            serde_json::Value::String(mode.clone()),
        )
        .is_ok_and(|m| descriptor.permission_modes.contains(&m))
    {
        return Err(AppError::bad_request("unknown permission mode"));
    }
    if spec.auto_followup.is_some_and(|o| !o.valid()) {
        return Err(AppError::bad_request(crate::auto_followup::THRESHOLD_OUT_OF_RANGE));
    }
    let picks = [spec.account_id.is_some(), spec.pool_id.is_some(), spec.no_account];
    if picks.iter().filter(|p| **p).count() > 1 {
        return Err(AppError::bad_request("pick one of account, pool or no account"));
    }
    Ok(ProfileSpec {
        harness,
        account_id: spec.account_id,
        pool_id: spec.pool_id,
        no_account: spec.no_account,
        model_alias: opt(spec.model_alias),
        effort: opt(spec.effort),
        permission_mode,
        service_tier: cctui_server_kernel::execution_settings::normalize_service_tier(
            opt(spec.service_tier).as_deref(),
        ),
        context_items: spec.context_items,
        auto_followup: spec.auto_followup.filter(|o| !o.is_empty()),
        auto_mode: spec
            .auto_mode
            .map(|r| crate::session_overrides::clean(r).map(Option::unwrap_or_default))
            .transpose()
            .map_err(AppError::bad_request)?,
    })
}

/// The account must be one the caller can launch on: owned, or shared to them.
#[tracing::instrument(target = "otel", skip_all)]
async fn account_usable(
    pool: &PgPool,
    user_id: Option<Uuid>,
    account_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM accounts a \
          WHERE a.id = $2 \
            AND ($1::uuid IS NULL OR a.user_id = $1 OR EXISTS ( \
                SELECT 1 FROM resource_shares s \
                 WHERE s.resource_type = 'account' AND s.resource_id = a.id \
                   AND s.grantee_id = $1 AND s.revoked_at IS NULL)))",
    )
    .bind(user_id)
    .bind(account_id)
    .fetch_one(pool)
    .await
}

#[tracing::instrument(target = "otel", skip_all)]
async fn pool_owned(
    pool: &PgPool,
    user_id: Option<Uuid>,
    pool_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM account_pools \
          WHERE id = $2 AND ($1::uuid IS NULL OR user_id = $1))",
    )
    .bind(user_id)
    .bind(pool_id)
    .fetch_one(pool)
    .await
}

/// `user_id` is the caller's owner filter: `None` (admin) matches the account
/// list's own scoping, so the picker cannot offer what this then rejects.
#[tracing::instrument(target = "otel", skip_all)]
async fn check_account(
    pool: &PgPool,
    user_id: Option<Uuid>,
    spec: &ProfileSpec,
) -> Result<(), AppError> {
    if let Some(account) = spec.account_id
        && !account_usable(pool, user_id, account).await?
    {
        return Err(AppError::bad_request("unknown account"));
    }
    if let Some(id) = spec.pool_id
        && !pool_owned(pool, user_id, id).await?
    {
        return Err(AppError::bad_request("unknown pool"));
    }
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn list_for_user(
    pool: &PgPool,
    user_id: Uuid,
) -> Result<Vec<SessionProfile>, sqlx::Error> {
    let rows: Vec<ProfileRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM session_profiles WHERE user_id = $1 \
         ORDER BY sort_order, created_at, lower(name)"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(SessionProfile::from).collect())
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn get(
    pool: &PgPool,
    user_id: Uuid,
    id: Uuid,
) -> Result<Option<SessionProfile>, sqlx::Error> {
    let row: Option<ProfileRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM session_profiles WHERE id = $1 AND user_id = $2"
    )))
    .bind(id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(SessionProfile::from))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn insert(
    pool: &PgPool,
    user_id: Uuid,
    name: &str,
    spec: &ProfileSpec,
) -> Result<SessionProfile, sqlx::Error> {
    let row: ProfileRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO session_profiles \
            (user_id, name, harness, account_id, pool_id, no_account, model_alias, effort, \
             permission_mode, service_tier, context_items, auto_followup, auto_mode, \
             sort_order) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, \
                 NULLIF($13::jsonb, '{{}}'::jsonb), \
                 (SELECT COALESCE(MAX(sort_order) + 1, 0) FROM session_profiles WHERE user_id = $1)) \
         RETURNING {COLS}"
    )))
    .bind(user_id)
    .bind(name)
    .bind(&spec.harness)
    .bind(spec.account_id)
    .bind(spec.pool_id)
    .bind(spec.no_account)
    .bind(spec.model_alias.as_deref())
    .bind(spec.effort.as_deref())
    .bind(spec.permission_mode.as_deref())
    .bind(spec.service_tier.as_deref())
    .bind(&spec.context_items)
    .bind(stored_override(spec))
    .bind(crate::session_overrides::stored(spec.auto_mode.as_ref()))
    .fetch_one(pool)
    .await?;
    Ok(row.into())
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn update(
    pool: &PgPool,
    user_id: Uuid,
    id: Uuid,
    name: Option<&str>,
    spec: Option<&ProfileSpec>,
) -> Result<Option<SessionProfile>, sqlx::Error> {
    let row: Option<ProfileRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE session_profiles SET \
            name = COALESCE($3, name), \
            harness = CASE WHEN $4 THEN $5 ELSE harness END, \
            account_id = CASE WHEN $4 THEN $6 ELSE account_id END, \
            pool_id = CASE WHEN $4 THEN $7 ELSE pool_id END, \
            no_account = CASE WHEN $4 THEN $8 ELSE no_account END, \
            model_alias = CASE WHEN $4 THEN $9 ELSE model_alias END, \
            effort = CASE WHEN $4 THEN $10 ELSE effort END, \
            permission_mode = CASE WHEN $4 THEN $11 ELSE permission_mode END, \
            service_tier = CASE WHEN $4 THEN $12 ELSE service_tier END, \
            context_items = CASE WHEN $4 THEN $13 ELSE context_items END, \
            auto_followup = CASE WHEN $4 THEN $14 ELSE auto_followup END, \
            auto_mode = NULLIF(COALESCE($15::jsonb, auto_mode), '{{}}'::jsonb), \
            updated_at = now() \
         WHERE id = $1 AND user_id = $2 RETURNING {COLS}"
    )))
    .bind(id)
    .bind(user_id)
    .bind(name)
    .bind(spec.is_some())
    .bind(spec.map(|s| s.harness.as_str()))
    .bind(spec.and_then(|s| s.account_id))
    .bind(spec.and_then(|s| s.pool_id))
    .bind(spec.is_some_and(|s| s.no_account))
    .bind(spec.and_then(|s| s.model_alias.as_deref()))
    .bind(spec.and_then(|s| s.effort.as_deref()))
    .bind(spec.and_then(|s| s.permission_mode.as_deref()))
    .bind(spec.and_then(|s| s.service_tier.as_deref()))
    .bind(spec.map(|s| s.context_items.clone()).unwrap_or_default())
    .bind(spec.and_then(stored_override))
    .bind(crate::session_overrides::stored(spec.and_then(|s| s.auto_mode.as_ref())))
    .fetch_optional(pool)
    .await?;
    Ok(row.map(SessionProfile::from))
}

/// `ids` must be a permutation of the caller's current set; anything else
/// (duplicate, stale, foreign or missing id) fails the whole call.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn reorder(pool: &PgPool, user_id: Uuid, ids: &[Uuid]) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let current: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM session_profiles WHERE user_id = $1 ORDER BY id FOR UPDATE",
    )
    .bind(user_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut sorted: Vec<Uuid> = ids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted.len() != ids.len() || sorted != current {
        tx.rollback().await?;
        return Ok(false);
    }

    for (rank, id) in ids.iter().enumerate() {
        sqlx::query(
            "UPDATE session_profiles SET sort_order = $3, updated_at = now() \
              WHERE id = $1 AND user_id = $2",
        )
        .bind(id)
        .bind(user_id)
        .bind(i32::try_from(rank).unwrap_or(i32::MAX))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn delete(pool: &PgPool, user_id: Uuid, id: Uuid) -> Result<bool, sqlx::Error> {
    let done = sqlx::query("DELETE FROM session_profiles WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// `GET /profiles` — the caller's profiles in their chosen order.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn list_profiles<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Vec<SessionProfile>>, AppError> {
    let rows = list_for_user(state.pool(), ctx.user_id).await?;
    Ok(Json(rows))
}

/// `POST /profiles` — create; 409 when the caller already has that name.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create_profile<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<CreateProfileRequest>,
) -> Result<(StatusCode, Json<SessionProfile>), AppError> {
    let name = clean_name(&req.name)?;
    let spec = clean_spec(req.spec)?;
    check_account(state.pool(), ctx.owner_filter(), &spec).await?;
    let row = insert(state.pool(), ctx.user_id, &name, &spec).await.map_err(db_err)?;
    Ok((StatusCode::CREATED, Json(row)))
}

/// `PATCH /profiles/{id}` — rename and/or replace the kit.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn update_profile<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(req): Json<UpdateProfileRequest>,
) -> Result<Json<SessionProfile>, AppError> {
    let name = req.name.as_deref().map(clean_name).transpose()?;
    let spec = req.spec.map(clean_spec).transpose()?;
    if let Some(spec) = &spec {
        check_account(state.pool(), ctx.owner_filter(), spec).await?;
    }
    let row = update(state.pool(), ctx.user_id, id, name.as_deref(), spec.as_ref())
        .await
        .map_err(db_err)?;
    row.map(Json).ok_or_else(|| AppError::not_found("profile not found"))
}

/// `PUT /profiles/order` — persist the panel order; body is the caller's full
/// id list, most-preferred first.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn reorder_profiles<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(req): Json<ReorderProfilesRequest>,
) -> Result<Json<Vec<SessionProfile>>, AppError> {
    if !reorder(state.pool(), ctx.user_id, &req.ids).await? {
        return Err(AppError::bad_request("order must list each of your profiles exactly once"));
    }
    let rows = list_for_user(state.pool(), ctx.user_id).await?;
    Ok(Json(rows))
}

/// `DELETE /profiles/{id}` — the caller's own profile only; sessions spawned
/// from it are untouched.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn delete_profile<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    if delete(state.pool(), ctx.user_id, id).await? {
        // Client keys bound to it are gone with it.
        state.auth_config().purge_all();
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::not_found("profile not found"))
    }
}

#[cfg(test)]
mod tests {
    use axum::response::IntoResponse;

    use super::*;

    fn spec(harness: &str, mode: Option<&str>) -> ProfileSpec {
        ProfileSpec {
            harness: harness.into(),
            account_id: None,
            pool_id: None,
            no_account: false,
            model_alias: Some(" fable ".into()),
            effort: Some(String::new()),
            service_tier: None,
            permission_mode: mode.map(str::to_string),
            context_items: Vec::new(),
            auto_followup: None,
            auto_mode: None,
        }
    }

    #[test]
    fn clean_spec_keeps_only_known_service_tiers() {
        let tier = |v: Option<&str>| {
            let mut sp = spec("codex", None);
            sp.service_tier = v.map(str::to_string);
            clean_spec(sp).expect("valid").service_tier
        };
        assert_eq!(tier(Some("fast")).as_deref(), Some("fast"));
        assert_eq!(tier(Some(" FAST ")).as_deref(), Some("fast"));
        assert_eq!(tier(Some("default")).as_deref(), Some("default"));
        assert_eq!(tier(Some("priority")), None);
        assert_eq!(tier(Some("")), None);
        assert_eq!(tier(None), None);
    }

    #[test]
    fn clean_spec_trims_and_drops_empty_knobs() {
        let s = clean_spec(spec(" codex ", Some("yolo"))).expect("valid");
        assert_eq!(s.harness, "codex");
        assert_eq!(s.model_alias.as_deref(), Some("fable"));
        assert_eq!(s.effort, None);
        assert_eq!(s.permission_mode.as_deref(), Some("yolo"));
    }

    #[test]
    fn clean_spec_accepts_every_harness() {
        for harness in cctui_proto::adapter::KNOWN_ADAPTERS {
            assert_eq!(clean_spec(spec(harness, None)).expect(harness).harness, harness);
        }
    }

    #[test]
    fn clean_spec_rejects_unknown_vocabulary() {
        assert_eq!(
            clean_spec(spec("kilo", None)).unwrap_err().into_response().status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            clean_spec(spec("claude-code", Some("sudo"))).unwrap_err().into_response().status(),
            StatusCode::BAD_REQUEST
        );
        assert!(clean_spec(spec("claude-code", Some(" "))).unwrap().permission_mode.is_none());
        let both =
            ProfileSpec { pool_id: Some(Uuid::new_v4()), no_account: true, ..spec("codex", None) };
        assert_eq!(clean_spec(both).unwrap_err().into_response().status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn clean_spec_checks_the_auto_followup_override() {
        use cctui_proto::api::auto_followup::{AutoFollowupThreshold, ThresholdUnit};
        let with = |enabled, unit, value| ProfileSpec {
            auto_followup: Some(AutoFollowupOverride {
                enabled,
                threshold: Some(AutoFollowupThreshold { unit, value }),
            }),
            ..spec("claude-code", None)
        };
        let bad = clean_spec(with(Some(true), ThresholdUnit::Percent, 150)).unwrap_err();
        assert_eq!(bad.into_response().status(), StatusCode::BAD_REQUEST);
        let zero = clean_spec(with(None, ThresholdUnit::Tokens, 0)).unwrap_err();
        assert_eq!(zero.into_response().status(), StatusCode::BAD_REQUEST);
        let ok = clean_spec(with(Some(true), ThresholdUnit::Percent, 80)).unwrap();
        assert_eq!(ok.auto_followup.and_then(|o| o.enabled), Some(true));
        let inherit = ProfileSpec {
            auto_followup: Some(AutoFollowupOverride::default()),
            ..spec("claude-code", None)
        };
        assert_eq!(clean_spec(inherit).unwrap().auto_followup, None, "all-inherit is no override");
    }

    #[tokio::test]
    async fn a_profile_stores_and_replaces_its_auto_followup_override() {
        use cctui_proto::api::auto_followup::{AutoFollowupThreshold, ThresholdUnit};
        let Some(url) = cctui_server_kernel::test_support::db_url("profile_auto_followup") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let owner: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) \
             VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
        )
        .bind(format!("profiles-followup-{}", Uuid::new_v4()))
        .fetch_one(&pool)
        .await
        .expect("insert user");
        let early = AutoFollowupOverride {
            enabled: Some(true),
            threshold: Some(AutoFollowupThreshold { unit: ThresholdUnit::Tokens, value: 90_000 }),
        };
        let kit = ProfileSpec {
            harness: "claude-code".into(),
            auto_followup: Some(early),
            ..ProfileSpec::default()
        };

        let created = insert(&pool, owner, "Early", &kit).await.expect("insert");
        assert_eq!(created.auto_followup, Some(early));
        let listed = list_for_user(&pool, owner).await.unwrap();
        assert_eq!(listed[0].auto_followup, Some(early));

        let renamed = update(&pool, owner, created.id, Some("Earlier"), None).await.unwrap();
        assert_eq!(renamed.unwrap().auto_followup, Some(early), "a rename keeps the kit");
        let plain = ProfileSpec { auto_followup: None, ..kit };
        let cleared = update(&pool, owner, created.id, None, Some(&plain)).await.unwrap();
        assert_eq!(cleared.unwrap().auto_followup, None, "the kit replaces the override");

        let rules = AutoModeRules {
            allow: Some(vec!["$defaults".into(), "Push to acme".into()]),
            ..AutoModeRules::default()
        };
        let with = |auto_mode| ProfileSpec { auto_mode, ..plain.clone() };
        for (sent, kept) in [
            (Some(rules.clone()), Some(rules.clone())),
            (None, Some(rules)),
            (Some(AutoModeRules::default()), None),
        ] {
            let saved = update(&pool, owner, created.id, None, Some(&with(sent))).await.unwrap();
            assert_eq!(saved.unwrap().auto_mode, kept);
        }

        sqlx::query("DELETE FROM users WHERE id = $1").bind(owner).execute(&pool).await.ok();
    }

    #[test]
    fn clean_name_requires_something_short() {
        assert_eq!(clean_name("  Orchestrator ").unwrap(), "Orchestrator");
        assert_eq!(
            clean_name("   ").unwrap_err().into_response().status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            clean_name(&"x".repeat(65)).unwrap_err().into_response().status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn profiles_crud_over_db() {
        let Some(url) = cctui_server_kernel::test_support::db_url("profiles_crud_over_db") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let suffix = Uuid::new_v4();
        let mk_user = |tag: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "INSERT INTO users (id, name, key_hash) \
                     VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
                )
                .bind(format!("profiles-{tag}-{suffix}"))
                .fetch_one(&pool)
                .await
                .expect("insert user")
            }
        };
        let owner = mk_user("owner").await;
        let other = mk_user("other").await;
        let account: Uuid =
            sqlx::query_scalar("INSERT INTO accounts (user_id, name) VALUES ($1, $2) RETURNING id")
                .bind(owner)
                .bind(format!("profiles-{suffix}"))
                .fetch_one(&pool)
                .await
                .expect("insert account");

        let pool_id: Uuid = sqlx::query_scalar(
            "INSERT INTO account_pools (user_id, name) VALUES ($1, $2) RETURNING id",
        )
        .bind(owner)
        .bind(format!("profiles-pool-{suffix}"))
        .fetch_one(&pool)
        .await
        .expect("insert pool");

        let kit = ProfileSpec {
            harness: "claude-code".into(),
            account_id: Some(account),
            pool_id: None,
            no_account: false,
            model_alias: Some("fable".into()),
            service_tier: None,
            effort: Some("medium".into()),
            permission_mode: Some("yolo".into()),
            ..ProfileSpec::default()
        };
        let created = insert(&pool, owner, "Orchestrator", &kit).await.expect("insert");
        assert_eq!(created.account_id, Some(account));
        assert_eq!(created.permission_mode.as_deref(), Some("yolo"));

        let dup = insert(&pool, owner, "Orchestrator", &kit).await.unwrap_err();
        assert_eq!(db_err(dup).into_response().status(), StatusCode::CONFLICT);
        assert!(insert(&pool, other, "Orchestrator", &kit).await.is_ok());

        assert!(account_usable(&pool, Some(owner), account).await.unwrap());
        assert!(!account_usable(&pool, Some(other), account).await.unwrap());
        assert!(pool_owned(&pool, Some(owner), pool_id).await.unwrap());
        assert!(!pool_owned(&pool, Some(other), pool_id).await.unwrap());
        // Admin (no owner filter) reaches any account or pool, matching the
        // scoping the account list itself uses to populate the picker.
        assert!(account_usable(&pool, None, account).await.unwrap());
        assert!(pool_owned(&pool, None, pool_id).await.unwrap());

        let pooled = ProfileSpec { account_id: None, pool_id: Some(pool_id), ..kit.clone() };
        let with_pool = insert(&pool, owner, "Pooled", &pooled).await.expect("insert pooled");
        assert_eq!(with_pool.pool_id, Some(pool_id));
        assert_eq!(with_pool.account_id, None);
        let clash = ProfileSpec { no_account: true, ..pooled.clone() };
        assert!(insert(&pool, owner, "Clash", &clash).await.is_err());

        let mine = list_for_user(&pool, owner).await.expect("list");
        assert_eq!(mine.iter().map(|p| p.id).collect::<Vec<_>>(), vec![created.id, with_pool.id]);

        let renamed = update(&pool, owner, created.id, Some("Deep review"), None)
            .await
            .expect("rename")
            .expect("found");
        assert_eq!(renamed.name, "Deep review");
        assert_eq!(renamed.model_alias.as_deref(), Some("fable"));

        let cleared =
            ProfileSpec { harness: "codex".into(), no_account: true, ..ProfileSpec::default() };
        let replaced = update(&pool, owner, created.id, None, Some(&cleared))
            .await
            .expect("replace")
            .expect("found");
        assert_eq!(replaced.name, "Deep review");
        assert_eq!(replaced.harness, "codex");
        assert_eq!(replaced.account_id, None);
        assert!(replaced.no_account);
        assert_eq!(replaced.effort, None);
        assert!(replaced.updated_at >= created.updated_at);

        assert!(update(&pool, other, created.id, Some("hijack"), None).await.unwrap().is_none());
        assert!(!delete(&pool, other, created.id).await.unwrap());
        assert!(delete(&pool, owner, created.id).await.unwrap());
        assert!(delete(&pool, owner, with_pool.id).await.unwrap());
        assert!(list_for_user(&pool, owner).await.unwrap().is_empty());

        sqlx::query("DELETE FROM users WHERE id = $1 OR id = $2")
            .bind(owner)
            .bind(other)
            .execute(&pool)
            .await
            .expect("cleanup");
    }

    #[tokio::test]
    async fn profile_order_over_db() {
        let Some(url) = cctui_server_kernel::test_support::db_url("profile_order_over_db") else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let suffix = Uuid::new_v4();
        let mk_user = |tag: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "INSERT INTO users (id, name, key_hash) \
                     VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
                )
                .bind(format!("order-{tag}-{suffix}"))
                .fetch_one(&pool)
                .await
                .expect("insert user")
            }
        };
        let owner = mk_user("owner").await;
        let other = mk_user("other").await;
        let kit = ProfileSpec { harness: "claude-code".into(), ..ProfileSpec::default() };

        let a = insert(&pool, owner, "A", &kit).await.expect("a");
        let b = insert(&pool, owner, "B", &kit).await.expect("b");
        let c = insert(&pool, owner, "C", &kit).await.expect("c");
        let theirs = insert(&pool, other, "Theirs", &kit).await.expect("theirs");

        assert_eq!((a.sort_order, b.sort_order, c.sort_order), (0, 1, 2));
        assert_eq!(theirs.sort_order, 0);
        let ids = |v: &[SessionProfile]| v.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(&list_for_user(&pool, owner).await.unwrap()), vec![a.id, b.id, c.id]);

        assert!(reorder(&pool, owner, &[c.id, a.id, b.id]).await.expect("reorder"));
        assert_eq!(ids(&list_for_user(&pool, owner).await.unwrap()), vec![c.id, a.id, b.id]);

        let d = insert(&pool, owner, "D", &kit).await.expect("d");
        assert_eq!(ids(&list_for_user(&pool, owner).await.unwrap()), vec![c.id, a.id, b.id, d.id]);

        assert!(delete(&pool, owner, a.id).await.unwrap());
        assert_eq!(ids(&list_for_user(&pool, owner).await.unwrap()), vec![c.id, b.id, d.id]);

        let rejected: Vec<Vec<Uuid>> = vec![
            vec![c.id, b.id],
            vec![c.id, b.id, d.id, d.id],
            vec![c.id, b.id, d.id, Uuid::new_v4()],
            vec![c.id, b.id, d.id, theirs.id],
            vec![theirs.id],
            vec![],
        ];
        for bad in rejected {
            assert!(!reorder(&pool, owner, &bad).await.expect("reorder runs"), "{bad:?}");
        }
        assert_eq!(ids(&list_for_user(&pool, owner).await.unwrap()), vec![c.id, b.id, d.id]);
        assert_eq!(ids(&list_for_user(&pool, other).await.unwrap()), vec![theirs.id]);

        sqlx::query("DELETE FROM users WHERE id = $1 OR id = $2")
            .bind(owner)
            .bind(other)
            .execute(&pool)
            .await
            .expect("cleanup");
    }

    #[tokio::test]
    async fn migration_backfills_existing_order() {
        let Some(url) =
            cctui_server_kernel::test_support::db_url("migration_backfills_existing_order")
        else {
            return;
        };
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .expect("connect test db");
        let suffix = Uuid::new_v4();
        let user: Uuid = sqlx::query_scalar(
            "INSERT INTO users (id, name, key_hash) \
             VALUES (gen_random_uuid(), $1, gen_random_uuid()::text) RETURNING id",
        )
        .bind(format!("backfill-{suffix}"))
        .fetch_one(&pool)
        .await
        .expect("insert user");

        for (name, age) in [("zeta", 3), ("alpha", 2), ("Beta", 1)] {
            sqlx::query(
                "INSERT INTO session_profiles (user_id, name, created_at, sort_order) \
                 VALUES ($1, $2, now() - ($3 || ' hours')::interval, 0)",
            )
            .bind(user)
            .bind(name)
            .bind(age.to_string())
            .execute(&pool)
            .await
            .expect("insert legacy row");
        }
        let names: Vec<String> =
            list_for_user(&pool, user).await.unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, vec!["zeta", "alpha", "Beta"]);

        let backfilled: Vec<i32> = sqlx::query_scalar(
            "SELECT (row_number() OVER (ORDER BY created_at, lower(name)))::int - 1 \
               FROM session_profiles WHERE user_id = $1",
        )
        .bind(user)
        .fetch_all(&pool)
        .await
        .expect("backfill shape");
        assert_eq!(backfilled, vec![0, 1, 2]);

        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user)
            .execute(&pool)
            .await
            .expect("cleanup");
    }
}
