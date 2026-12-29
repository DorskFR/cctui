//! Machines kept to themselves (`machines.isolated`).
//!
//! Nothing passes between such a machine and any other through an agent: its key
//! reaches only [`machine_route`], and no session tool crosses its border in
//! either direction. The person's own page, their schedules and the programs that
//! start work there are untouched.

use sqlx::PgPool;
use uuid::Uuid;

use crate::error::AppError;

/// What a tool answers at the border, from either side of it.
pub const APART: &str = "one of the two machines is kept to itself: its sessions and those of \
     other machines can't start, message or read each other. Only the person can change that, in \
     the machine's settings. Don't look for another way; tell them if you need it.";

/// What the key of an isolated machine is told outside its routes.
const CLOSED: &str = "this machine is kept to itself: its key reaches only its own sessions, on \
     the routes its daemon needs";

/// SQL: the machines `$a` and `$b` are two, or one is unknown, and an isolated
/// one is among them.
#[macro_export]
macro_rules! machines_apart {
    ($a:literal, $b:literal) => {
        concat!(
            "(",
            $a,
            " IS DISTINCT FROM ",
            $b,
            " AND EXISTS (SELECT 1 FROM machines iso WHERE iso.isolated AND iso.id IN (",
            $a,
            ", ",
            $b,
            ")))"
        )
    };
}

/// SQL: the machine the session `$2` runs on, or is being started on.
macro_rules! place_of {
    () => {
        "COALESCE((SELECT machine_uuid FROM sessions WHERE id = $2), \
                  (SELECT machine_id FROM machine_launches \
                    WHERE session_id = $2 OR registered_session_id = $2 \
                    ORDER BY created_at DESC LIMIT 1))"
    };
}

#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
pub async fn is_isolated(pool: &PgPool, machine: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM machines WHERE id = $1 AND isolated)")
        .bind(machine)
        .fetch_one(pool)
        .await
}

#[tracing::instrument(target = "otel", skip_all)]
pub async fn machines_apart(pool: &PgPool, a: Option<Uuid>, b: Option<Uuid>) -> sqlx::Result<bool> {
    if a == b {
        return Ok(false);
    }
    sqlx::query_scalar(concat!("SELECT ", machines_apart!("$1::uuid", "$2::uuid")))
        .bind(a)
        .bind(b)
        .fetch_one(pool)
        .await
}

pub async fn refuse_apart(pool: &PgPool, a: Option<Uuid>, b: Option<Uuid>) -> Result<(), AppError> {
    if machines_apart(pool, a, b).await? { Err(AppError::forbidden(APART)) } else { Ok(()) }
}

/// Refuses when any of `others` runs across the border from `session`. An id
/// that is no session is left to the caller's own check.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session))]
pub async fn refuse_apart_sessions(
    pool: &PgPool,
    session: &str,
    others: &[String],
) -> Result<(), AppError> {
    let apart: bool = sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM sessions me JOIN sessions o ON o.id = ANY($2) \
          WHERE me.id = $1 AND ",
        machines_apart!("me.machine_uuid", "o.machine_uuid"),
        ")"
    ))
    .bind(session)
    .bind(others)
    .fetch_one(pool)
    .await?;
    if apart { Err(AppError::forbidden(APART)) } else { Ok(()) }
}

/// Where the key of an isolated machine may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineRoute<'a> {
    Denied,
    Open,
    /// Only for a session on this very machine.
    Session(&'a str),
    /// Only for this very machine.
    Own(&'a str),
}

/// What a daemon reads under `/daemon/sessions/{id}/`.
const SESSION_READS: &[&str] =
    &["gateway-env", "token-valid", "limits", "context", "peers", "peer-conversation"];

/// What it posts there for its sessions.
const SESSION_CALLS: &[&str] = &[
    "user-actions",
    "outcome",
    "timer",
    "schedule",
    "context",
    "room",
    "message-peer",
    "voice-notes",
    "images",
    "spawn-child",
    "message-child",
    "archive-child",
    "answer-child",
    "detach-child",
    "child-completion",
];

/// The routes a daemon needs. Everything not named here is denied to an isolated
/// machine, routes added later included.
#[must_use]
pub fn machine_route<'a>(method: &http::Method, path: &'a str) -> MachineRoute<'a> {
    let segments: Vec<&str> = path.split('/').skip(1).collect();
    if path.contains('%') || segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return MachineRoute::Denied;
    }
    let ["api", "v1", rest @ ..] = segments.as_slice() else { return MachineRoute::Denied };
    match (method.as_str(), rest) {
        (
            "GET",
            ["version"]
            | ["manifest", "daemon"]
            | ["daemon", "ws" | "version"]
            | ["daemon", "binary", _],
        )
        | ("PUT", ["daemon", "blobs", _])
        | ("POST", ["daemon", "auth"] | ["daemon", "update-hook", _]) => MachineRoute::Open,
        ("GET", ["machines", id, "status"]) => MachineRoute::Own(id),
        ("GET", ["daemon", "sessions", id, call]) if SESSION_READS.contains(call) => {
            MachineRoute::Session(id)
        }
        ("POST", ["daemon", "sessions", id, call]) if SESSION_CALLS.contains(call) => {
            MachineRoute::Session(id)
        }
        ("POST", ["daemon", "sessions", id, "user-actions", "tick"]) => MachineRoute::Session(id),
        _ => MachineRoute::Denied,
    }
}

/// The session a daemon route acts as, whatever the call.
fn acts_as(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v1/daemon/sessions/")?.split('/').next().filter(|id| !id.is_empty())
}

/// Holds the key of `machine` to its side of the border: an isolated machine to
/// [`machine_route`], and every other one away from an isolated one's sessions.
#[tracing::instrument(target = "otel", skip_all, fields(machine_id = %machine))]
pub(crate) async fn admit(
    pool: &PgPool,
    machine: Uuid,
    method: &http::Method,
    path: &str,
) -> Result<(), AppError> {
    let session = match machine_route(method, path) {
        MachineRoute::Open => return Ok(()),
        MachineRoute::Session(id) => id,
        MachineRoute::Own(id) if Uuid::parse_str(id).is_ok_and(|id| id == machine) => return Ok(()),
        MachineRoute::Own(_) | MachineRoute::Denied => {
            if is_isolated(pool, machine).await? {
                tracing::warn!(%machine, %method, path, "refused at the border of an isolated machine");
                return Err(AppError::forbidden(CLOSED));
            }
            let Some(id) = acts_as(path) else { return Ok(()) };
            id
        }
    };
    let (isolated, place, known): (bool, Option<Uuid>, bool) = sqlx::query_as(concat!(
        "SELECT EXISTS (SELECT 1 FROM machines WHERE id = $1 AND isolated), ",
        place_of!(),
        ", EXISTS (SELECT 1 FROM sessions WHERE id = $2) \
           OR EXISTS (SELECT 1 FROM machine_launches \
                       WHERE session_id = $2 OR registered_session_id = $2) \
           OR EXISTS (SELECT 1 FROM session_tokens WHERE session_id = $2)"
    ))
    .bind(machine)
    .bind(session)
    .fetch_one(pool)
    .await?;
    let refused = if isolated {
        // An id no table knows has nothing bound to it that could leak.
        known && place != Some(machine)
    } else {
        place.is_some() && machines_apart(pool, Some(machine), place).await?
    };
    if refused {
        tracing::warn!(%machine, %session, "refused at the border of an isolated machine");
        return Err(AppError::forbidden(APART));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use http::Method;

    use super::{MachineRoute, acts_as, machine_route};

    #[test]
    fn only_plain_daemon_paths_are_open() {
        let (get, post) = (Method::GET, Method::POST);
        assert_eq!(machine_route(&get, "/api/v1/daemon/ws"), MachineRoute::Open);
        assert_eq!(
            machine_route(&get, "/api/v1/daemon/sessions/s-1/peers"),
            MachineRoute::Session("s-1")
        );
        assert_eq!(machine_route(&get, "/api/v1/machines/m/status"), MachineRoute::Own("m"));
        for (method, path) in [
            (&get, "/api/v1/ws"),
            (&get, "/api/v1/sessions"),
            (&get, "/api/v1/sessions/s-1/conversation"),
            (&post, "/api/v1/sessions/s-1/message"),
            (&post, "/api/v1/sessions/spawn"),
            (&get, "/api/v1/daemon/sessions/s-1"),
            (&get, "/api/v1/daemon/sessions/s-1/new-thing"),
            (&get, "/api/v1/daemon/sessions/s%2D1/peers"),
            (&get, "/api/v1/daemon/sessions//peers"),
            (&get, "/api/v1/daemon/sessions/../ws"),
            (&get, "/api/v1/daemon/sessions/s-1/peers/"),
            (&post, "/api/v1/daemon/sessions/s-1/peers"),
            (&post, "/api/v1/enroll"),
            (&get, "/"),
            (&get, "/API/v1/daemon/ws"),
        ] {
            assert_eq!(machine_route(method, path), MachineRoute::Denied, "{method} {path}");
        }
    }

    #[test]
    fn a_daemon_route_names_the_session_it_acts_as() {
        assert_eq!(acts_as("/api/v1/daemon/sessions/s-1/new-thing"), Some("s-1"));
        assert_eq!(acts_as("/api/v1/daemon/ws"), None);
        assert_eq!(acts_as("/api/v1/sessions/s-1"), None);
    }
}
