//! Machine groups: named sets of machines a filter's `groups` key names.
//!
//! A group only widens which machines an item names. Whose machines an item
//! may run on is still decided by [`super::filter_matches`].

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::context::SessionsContext;
use crate::error::AppError;
use cctui_proto::api::context::{MachineGroup, MachineGroupSpec};

pub const MAX_GROUPS: i64 = 200;
const MAX_MEMBERS: usize = 500;

const COLS: &str = "id, user_id, name, machine_ids, created_at, updated_at";

type Row = (Uuid, Uuid, String, Vec<Uuid>, DateTime<Utc>, DateTime<Utc>);

fn group((id, user_id, name, machines, created_at, updated_at): Row) -> MachineGroup {
    MachineGroup {
        id,
        user_id,
        name,
        machine_ids: machines.iter().map(Uuid::to_string).collect(),
        created_at,
        updated_at,
    }
}

fn db_err(e: sqlx::Error) -> AppError {
    AppError::or_conflict(e, "a group of that name already exists")
}

fn not_found() -> AppError {
    AppError::not_found("machine group not found")
}

/// The name trimmed and the members as sorted, distinct machine ids.
pub fn clean(spec: &MachineGroupSpec) -> Result<(String, Vec<Uuid>), AppError> {
    let bad = |m: &'static str| AppError::bad_request(m);
    let name = spec.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(bad("a group name is required (max 64)"));
    }
    let mut ids = spec
        .machine_ids
        .iter()
        .map(|v| Uuid::parse_str(v.trim()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| bad("a group lists machines by id"))?;
    ids.sort();
    ids.dedup();
    if ids.len() > MAX_MEMBERS {
        return Err(bad("a group holds at most 500 machines"));
    }
    Ok((name, ids))
}

/// 422 unless every id is a live machine, and the caller's own unless an admin.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn check_members(pool: &PgPool, ctx: &AuthContext, ids: &[Uuid]) -> Result<(), AppError> {
    if ids.is_empty() {
        return Ok(());
    }
    let usable: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM machines WHERE id = ANY($1) AND deleted_at IS NULL AND ($3 OR user_id = $2)",
    )
    .bind(ids)
    .bind(ctx.user_id)
    .bind(ctx.is_admin())
    .fetch_all(pool)
    .await?;
    let refused: Vec<String> =
        ids.iter().filter(|id| !usable.contains(id)).map(Uuid::to_string).collect();
    if refused.is_empty() {
        return Ok(());
    }
    Err(AppError::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        format!(
            "not a machine of yours: {}. Only an admin can group another user's machines",
            refused.join(", ")
        ),
    ))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn list(pool: &PgPool, user_id: Uuid) -> Result<Vec<MachineGroup>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM machine_groups WHERE user_id = $1 ORDER BY lower(name), id"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(group).collect())
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn create(
    pool: &PgPool,
    ctx: &AuthContext,
    spec: MachineGroupSpec,
) -> Result<MachineGroup, AppError> {
    let (name, ids) = clean(&spec)?;
    check_members(pool, ctx, &ids).await?;
    let held: i64 = sqlx::query_scalar("SELECT count(*) FROM machine_groups WHERE user_id = $1")
        .bind(ctx.user_id)
        .fetch_one(pool)
        .await?;
    if held >= MAX_GROUPS {
        return Err(AppError::conflict("too many machine groups (max 200)"));
    }
    let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO machine_groups (user_id, name, machine_ids) VALUES ($1, $2, $3) \
         RETURNING {COLS}"
    )))
    .bind(ctx.user_id)
    .bind(name)
    .bind(ids)
    .fetch_one(pool)
    .await
    .map_err(db_err)?;
    Ok(group(row))
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn update(
    pool: &PgPool,
    ctx: &AuthContext,
    id: Uuid,
    spec: MachineGroupSpec,
) -> Result<MachineGroup, AppError> {
    let (name, ids) = clean(&spec)?;
    check_members(pool, ctx, &ids).await?;
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE machine_groups SET name = $3, machine_ids = $4, updated_at = now() \
         WHERE id = $1 AND user_id = $2 RETURNING {COLS}"
    )))
    .bind(id)
    .bind(ctx.user_id)
    .bind(name)
    .bind(ids)
    .fetch_optional(pool)
    .await
    .map_err(db_err)?;
    row.map(group).ok_or_else(not_found)
}

/// 409 while an item of the owner's still names the group: dropping the key
/// would silently widen that item to every machine in its reach.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %user_id))]
pub async fn delete(pool: &PgPool, user_id: Uuid, id: Uuid) -> Result<(), AppError> {
    let users: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM context_items \
          WHERE user_id = $1 \
            AND (filters->'groups' ? $2 OR pending->'match'->'groups' ? $2) \
          ORDER BY name",
    )
    .bind(user_id)
    .bind(id.to_string())
    .fetch_all(pool)
    .await?;
    if !users.is_empty() {
        return Err(AppError::conflict(format!(
            "still used by: {}. Remove the group from them first",
            users.join(", ")
        )));
    }
    let done = sqlx::query("DELETE FROM machine_groups WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(not_found());
    }
    Ok(())
}

/// `GET /context/groups`.
pub async fn list_groups<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
) -> Result<Json<Vec<MachineGroup>>, AppError> {
    Ok(Json(list(state.pool(), ctx.user_id).await?))
}

/// `POST /context/groups`.
pub async fn create_group<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Json(spec): Json<MachineGroupSpec>,
) -> Result<(StatusCode, Json<MachineGroup>), AppError> {
    Ok((StatusCode::CREATED, Json(create(state.pool(), &ctx, spec).await?)))
}

/// `PATCH /context/groups/{id}`.
pub async fn update_group<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
    Json(spec): Json<MachineGroupSpec>,
) -> Result<Json<MachineGroup>, AppError> {
    Ok(Json(update(state.pool(), &ctx, id, spec).await?))
}

/// `DELETE /context/groups/{id}`.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub async fn delete_group<S: SessionsContext>(
    State(state): State<S>,
    Extension(ctx): Extension<AuthContext>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    delete(state.pool(), ctx.user_id, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Scope;
    use crate::routes::context::{
        ContextItemSpec, ContextMatch, SpawnScope, clean_spec, get_one, insert, propose, reach,
        revisions, scope_matches, settle_item,
    };

    async fn test_pool(tag: &str) -> Option<PgPool> {
        let url = cctui_server_kernel::test_support::db_url(tag)?;
        Some(
            sqlx::postgres::PgPoolOptions::new()
                .max_connections(2)
                .connect(&url)
                .await
                .expect("connect test db"),
        )
    }

    async fn seed_user(pool: &PgPool) -> Uuid {
        let uid = Uuid::new_v4();
        sqlx::query("INSERT INTO users (id, name, key_hash) VALUES ($1, $2, $3)")
            .bind(uid)
            .bind(format!("ctx-group-{uid}"))
            .bind(format!("hctx-group-{uid}"))
            .execute(pool)
            .await
            .expect("seed user");
        uid
    }

    async fn seed_machine(pool: &PgPool, uid: Uuid) -> Uuid {
        let mid = Uuid::new_v4();
        sqlx::query("INSERT INTO machines (id, user_id, name, key_hash) VALUES ($1, $2, $3, $4)")
            .bind(mid)
            .bind(uid)
            .bind(format!("m-{mid}"))
            .bind(format!("mk-{mid}"))
            .execute(pool)
            .await
            .expect("seed machine");
        mid
    }

    async fn cleanup(pool: &PgPool, users: &[Uuid]) {
        for table in ["context_items", "machine_groups", "machines"] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM {table} WHERE user_id = ANY($1)"
            )))
            .bind(users)
            .execute(pool)
            .await
            .ok();
        }
        sqlx::query("DELETE FROM users WHERE id = ANY($1)").bind(users).execute(pool).await.ok();
    }

    fn human(user_id: Uuid, admin: bool) -> AuthContext {
        let mut scopes = vec![Scope::Read, Scope::Dispatch];
        if admin {
            scopes.push(Scope::Admin);
        }
        AuthContext {
            user_id,
            key_id: Uuid::nil(),
            machine_id: None,
            scopes: scopes.into_iter().collect(),
            expires_at: None,
        }
    }

    fn named(name: &str, machines: &[Uuid]) -> MachineGroupSpec {
        MachineGroupSpec {
            name: name.into(),
            machine_ids: machines.iter().map(Uuid::to_string).collect(),
        }
    }

    fn rule(name: &str, groups: &[&str]) -> ContextItemSpec {
        clean_spec(ContextItemSpec {
            kind: "rule".into(),
            name: name.into(),
            title: format!("T {name}"),
            body: "v1".into(),
            match_: ContextMatch {
                groups: groups.iter().map(|g| (*g).to_owned()).collect(),
                ..ContextMatch::default()
            },
            ..ContextItemSpec::default()
        })
        .expect("valid")
    }

    fn on(machine: Uuid, owner: Uuid) -> SpawnScope {
        SpawnScope {
            machine_id: Some(machine.to_string()),
            machine_owner: Some(owner),
            ..SpawnScope::default()
        }
    }

    #[tokio::test]
    async fn a_group_reaches_its_members_and_only_within_the_owners_reach() {
        let Some(pool) = test_pool("context_groups").await else { return };
        let (uid, other) = (seed_user(&pool).await, seed_user(&pool).await);
        let (a, b) = (seed_machine(&pool, uid).await, seed_machine(&pool, uid).await);
        let theirs = seed_machine(&pool, other).await;
        let (me, admin) = (human(uid, false), human(uid, true));

        let err = create(&pool, &me, named("Mixed", &[a, theirs])).await.expect_err("foreign");
        assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let workers = create(&pool, &me, named(" Workers ", &[a])).await.expect("created");
        assert_eq!(
            (workers.name.as_str(), &workers.machine_ids),
            ("Workers", &vec![a.to_string()])
        );
        let err = create(&pool, &me, named("workers", &[])).await.expect_err("same name");
        assert_eq!(err.status(), StatusCode::CONFLICT);
        let wide = create(&pool, &admin, named("Wide", &[a, theirs])).await.expect("an admin may");
        let foreign =
            create(&pool, &human(other, false), named("Theirs", &[theirs])).await.unwrap();

        let spec = reach::resolve_owned_spec(&pool, &me, uid, rule("by-name", &["workers"]), &[])
            .await
            .expect("a group resolves by name");
        assert_eq!(spec.match_.groups, [workers.id.to_string()]);
        let err =
            reach::resolve_owned_spec(&pool, &me, uid, rule("x", &[&foreign.id.to_string()]), &[])
                .await
                .expect_err("another user's group is unknown");
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);

        let item = insert(&pool, uid, &spec, None, None).await.unwrap();
        assert_eq!(item.match_.group_machines, [a.to_string()]);
        assert!(scope_matches(&item, &on(a, uid)));
        assert!(!scope_matches(&item, &on(b, uid)), "not a member");

        update(&pool, &me, workers.id, named("Workers", &[a, b])).await.expect("members changed");
        let item = get_one(&pool, uid, item.id).await.unwrap().unwrap();
        assert!(scope_matches(&item, &on(b, uid)), "membership is read at resolution");

        let via_wide = rule("wide", &[&wide.id.to_string()]);
        let via_wide = insert(&pool, uid, &via_wide, None, None).await.unwrap();
        assert!(via_wide.match_.group_machines.contains(&theirs.to_string()));
        assert!(
            !scope_matches(&via_wide, &on(theirs, other)),
            "a group never carries an owner-reach item onto another user's machine"
        );

        update(&pool, &me, workers.id, named("Workers", &[])).await.unwrap();
        let item = get_one(&pool, uid, item.id).await.unwrap().unwrap();
        assert!(!scope_matches(&item, &on(a, uid)), "an empty group matches no machine");

        let err = delete(&pool, uid, workers.id).await.expect_err("still named by an item");
        assert_eq!(err.status(), StatusCode::CONFLICT);
        assert!(err.message().contains("by-name"), "{}", err.message());
        crate::routes::context::delete(&pool, uid, item.id).await.unwrap();
        delete(&pool, uid, workers.id).await.expect("unused now");
        let err = delete(&pool, uid, foreign.id).await.expect_err("not the caller's");
        assert_eq!(err.status(), StatusCode::NOT_FOUND);
        assert_eq!(list(&pool, uid).await.unwrap().len(), 1);

        cleanup(&pool, &[uid, other]).await;
    }

    #[tokio::test]
    async fn every_live_save_keeps_a_revision_and_a_proposal_keeps_none_until_approved() {
        let Some(pool) = test_pool("context_revisions").await else { return };
        let (uid, other) = (seed_user(&pool).await, seed_user(&pool).await);
        let me = human(uid, false);

        let item = insert(&pool, uid, &rule("r", &[]), None, None).await.unwrap();
        let mut next = rule("r", &[]);
        next.body = "v2".into();
        crate::routes::context::update(&pool, uid, item.id, &next, None).await.unwrap().unwrap();
        let revs = revisions::list(&pool, uid, item.id).await.unwrap().expect("the owner's");
        assert_eq!(revs.iter().map(|r| r.version).collect::<Vec<_>>(), [2, 1]);
        assert_eq!((revs[0].spec.body.as_str(), revs[1].spec.body.as_str()), ("v2", "v1"));
        assert!(revisions::list(&pool, other, item.id).await.unwrap().is_none());

        let mut proposed = rule("r", &[]);
        proposed.body = "v3 by an agent".into();
        let held = propose(&pool, uid, item.id, &proposed, "sess-1").await.unwrap().unwrap();
        assert_eq!(revisions::list(&pool, uid, item.id).await.unwrap().unwrap().len(), 2);
        settle_item(&pool, &me, &held, true).await.expect("approved");
        let revs = revisions::list(&pool, uid, item.id).await.unwrap().unwrap();
        assert_eq!((revs[0].version, revs[0].spec.body.as_str()), (3, "v3 by an agent"));
        assert_eq!(revs[0].by_session.as_deref(), Some("sess-1"));

        for n in 0..revisions::MAX_REVISIONS {
            next.body = format!("edit {n}");
            crate::routes::context::update(&pool, uid, item.id, &next, None).await.unwrap();
        }
        let revs = revisions::list(&pool, uid, item.id).await.unwrap().unwrap();
        assert_eq!(revs.len(), usize::try_from(revisions::MAX_REVISIONS).unwrap());
        assert_eq!(revs[0].version, 3 + revisions::MAX_REVISIONS);

        cleanup(&pool, &[uid, other]).await;
    }
}
