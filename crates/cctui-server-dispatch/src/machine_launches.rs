//! Durable machine launch identities without prompts, environment or credentials.
use cctui_server_kernel::commands::FailedSpawnRow;
use sqlx::PgPool;
use uuid::Uuid;

pub use cctui_server_kernel::dispatch_types::Launch;

/// `false` when the daemon already said that it has this start.
#[tracing::instrument(target = "otel", skip_all, fields(command_id = %command, user_id = %actor))]
pub async fn prepare(
    pool: &PgPool,
    command: Uuid,
    actor: Uuid,
    row: &FailedSpawnRow,
) -> Result<bool, sqlx::Error> {
    let prepared = cctui_telemetry::db::traced("INSERT INTO machine_launches (command_id,session_id,machine_id,user_id,acting_user_id,adapter_id,working_dir,name,model,effort) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT (command_id) DO UPDATE SET state='prepared',updated_at=now() WHERE machine_launches.state IN ('prepared','delivered') AND machine_launches.session_id=EXCLUDED.session_id AND machine_launches.machine_id=EXCLUDED.machine_id", |sql| sqlx::query(sql)
        .bind(command).bind(&row.session_id).bind(row.machine_id).bind(row.user_id).bind(actor)
        .bind(&row.adapter_id).bind(&row.working_dir).bind(&row.name).bind(&row.model).bind(&row.effort).execute(pool)).await?;
    if prepared.rows_affected() > 0 {
        return Ok(true);
    }
    let state: String =
        sqlx::query_scalar("SELECT state FROM machine_launches WHERE command_id=$1")
            .bind(command)
            .fetch_one(pool)
            .await?;
    if matches!(state.as_str(), "accepted" | "registered") {
        Ok(false)
    } else {
        Err(sqlx::Error::Protocol(format!("start {command} was already tried: {state}")))
    }
}

#[tracing::instrument(target = "otel", skip_all, fields(command_id = %command))]
pub async fn delivered(pool: &PgPool, command: Uuid) -> Result<(), sqlx::Error> {
    cctui_telemetry::db::traced("UPDATE machine_launches SET state='delivered',updated_at=now() WHERE command_id=$1 AND state='prepared'", |sql| sqlx::query(sql)
        .bind(command).execute(pool)).await?;
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(command_id = %command))]
pub async fn delivery_failed(
    pool: &PgPool,
    command: Uuid,
    detail: &str,
) -> Result<(), sqlx::Error> {
    cctui_telemetry::db::traced("UPDATE machine_launches SET state='delivery_failed',detail=$2,updated_at=now() WHERE command_id=$1 AND state='prepared'", |sql| sqlx::query(sql)
        .bind(command).bind(detail).execute(pool)).await?;
    Ok(())
}

/// Only the target machine and its owner may settle this command. A late
/// refusal cannot replace a session that already registered successfully.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(command_id = %command, machine_id = %machine, user_id = %owner)
)]
pub async fn verdict(
    pool: &PgPool,
    command: Uuid,
    machine: Uuid,
    owner: Uuid,
    ok: bool,
    detail: Option<&str>,
) -> Result<Option<Launch>, sqlx::Error> {
    sqlx::query_as("UPDATE machine_launches SET state=CASE WHEN $4 THEN 'accepted' ELSE 'refused' END, detail=$5,updated_at=now() WHERE command_id=$1 AND machine_id=$2 AND user_id=$3 AND state IN ('prepared','delivered','accepted') RETURNING command_id,session_id,registered_session_id,machine_id,user_id,acting_user_id,adapter_id,working_dir,name,model,effort,state,detail")
        .bind(command).bind(machine).bind(owner).bind(ok).bind(detail).fetch_optional(pool).await
}

/// Attach the canonical worker identity only after the host has authenticated
/// the announcing machine and checked the launch-key ownership.
#[tracing::instrument(
    target = "otel",
    skip_all,
    fields(session_id = %session, machine_id = %machine, user_id = %owner)
)]
pub async fn registered(
    pool: &PgPool,
    key: &str,
    session: &str,
    machine: Uuid,
    owner: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE machine_launches SET state='registered',registered_session_id=$2,updated_at=now() WHERE session_id=$1 AND machine_id=$3 AND user_id=$4 AND (registered_session_id IS NULL OR registered_session_id=$2) AND state NOT IN ('refused','delivery_failed')")
        .bind(key).bind(session).bind(machine).bind(owner).execute(pool).await?;
    Ok(())
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = ?actor))]
pub async fn find(
    pool: &PgPool,
    identity: &str,
    actor: Option<Uuid>,
) -> Result<Option<Launch>, sqlx::Error> {
    sqlx::query_as("SELECT command_id,session_id,registered_session_id,machine_id,user_id,acting_user_id,adapter_id,working_dir,name,model,effort,state,detail FROM machine_launches WHERE (command_id::text=$1 OR session_id=$1 OR registered_session_id=$1) AND ($2::uuid IS NULL OR acting_user_id=$2)")
        .bind(identity).bind(actor).fetch_optional(pool).await
}

/// What a launch says when its daemon took the frame and then went silent.
pub use cctui_server_kernel::dispatch_types::NEVER_CONFIRMED as NEVER_ANSWERED;

/// Fails the launches still unanswered `after_secs` past delivery.
///
/// A launch with files gets the time its machine may take to fetch them.
/// The flip is atomic, so with several replicas sweeping each launch is
/// returned to exactly one of them.
#[tracing::instrument(target = "otel", skip_all, fields(after_secs))]
pub async fn expire_delivered(
    pool: &PgPool,
    after_secs: i64,
    detail: &str,
) -> Result<Vec<Launch>, sqlx::Error> {
    cctui_telemetry::db::traced("UPDATE machine_launches ml SET state='delivery_failed',detail=$2,updated_at=now() WHERE ml.state='delivered' AND ml.registered_session_id IS NULL AND ml.updated_at < now() - ($1::bigint + COALESCE((SELECT sum(a.size) FROM session_attachments a WHERE a.session_id=ml.session_id),0)::float8/524288) * interval '1 second' AND NOT EXISTS (SELECT 1 FROM sessions s WHERE s.id=ml.session_id) RETURNING command_id,session_id,registered_session_id,machine_id,user_id,acting_user_id,adapter_id,working_dir,name,model,effort,state,detail", |sql| sqlx::query_as(sql)
        .bind(after_secs).bind(detail).fetch_all(pool)).await
}
