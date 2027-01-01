//! Machines kept to themselves (`machines.isolated`).
//!
//! Nothing passes between such a machine and any other through an agent: its key
//! and those of the other machines beside it reach only [`machine_route`], and no
//! session tool crosses its border in either direction. The person's own page,
//! their schedules and the programs that start work there are untouched.

use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::AuthContext;
use crate::error::AppError;

/// What a tool answers at the border, from either side of it.
pub const APART: &str = "one of the two machines is kept to itself: its sessions and those of \
     other machines can't start, message or read each other. Only an admin can change that, in \
     the machine's settings. Don't look for another way; tell your user if you need it.";

/// What the key of an isolated machine is told outside its routes.
const CLOSED: &str = "this machine is kept to itself: its key reaches only its own sessions, on \
     the routes its daemon needs";

/// What the key of another machine is told there while one is isolated.
const BESIDE: &str = "another machine of this person is kept to itself, so a machine's key reaches \
     only the sessions of its own, on the routes its daemon needs. Only an admin can change \
     that, in the other machine's settings. Don't look for another way; tell your user if you \
     need it.";

/// What a machine's key is told about a session of another machine.
const ELSEWHERE: &str = "that session doesn't run on this machine: a machine's key acts only as \
     the sessions of its own";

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

/// Whether the machine of this key is isolated, and whether another is that its
/// user owns or was ever given: sessions there outlive a grant.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
async fn isolated_here_or_beside(pool: &PgPool, ctx: &AuthContext) -> sqlx::Result<(bool, bool)> {
    sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM machines WHERE id = $1 AND isolated), \
                EXISTS (SELECT 1 FROM machines iso \
                         WHERE iso.isolated AND iso.id IS DISTINCT FROM $1 \
                           AND (iso.user_id = $2 \
                                OR EXISTS (SELECT 1 FROM resource_shares g \
                                            WHERE g.resource_type = 'machine' \
                                              AND g.resource_id = iso.id AND g.grantee_id = $2)))",
    )
    .bind(ctx.machine_id)
    .bind(ctx.user_id)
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

/// Where the key of a machine may go once it or one beside it is isolated.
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
/// machine and to those beside it, routes added later included.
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
        ("POST", ["daemon", "sessions", id, "user-actions", "tick"])
        | ("GET", ["daemon", "sessions", id, "blobs", _]) => MachineRoute::Session(id),
        _ => MachineRoute::Denied,
    }
}

/// What `cctui-admin skills` calls with the key of its machine. None of it tells
/// of a session or reaches one.
fn skill_route(method: &http::Method, path: &str) -> bool {
    matches!(*method, http::Method::GET | http::Method::PUT)
        && path
            .strip_prefix("/api/v1/skills/")
            .is_some_and(|name| !name.is_empty() && !name.contains(['/', '%']))
}

/// The session a daemon route acts as, whatever the call.
fn acts_as(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v1/daemon/sessions/")?.split('/').next().filter(|id| !id.is_empty())
}

/// Holds a machine's key to the sessions it may act as, its own machine's: they
/// can hold more rights than any session there.
///
/// And to its side of the border: an isolated machine keeps to [`machine_route`],
/// and so does every other one beside it, which leaves no session to look up. An
/// ordinary route may name one in its path, its query or its body, or list all.
#[tracing::instrument(target = "otel", skip_all, fields(user_id = %ctx.user_id))]
pub(crate) async fn admit(
    pool: &PgPool,
    ctx: &AuthContext,
    method: &http::Method,
    path: &str,
) -> Result<(), AppError> {
    let machine = ctx.machine_id;
    let session = match machine_route(method, path) {
        MachineRoute::Open => return Ok(()),
        MachineRoute::Session(id) => id,
        MachineRoute::Own(id) if Uuid::parse_str(id).is_ok_and(|id| machine == Some(id)) => {
            return Ok(());
        }
        MachineRoute::Own(_) | MachineRoute::Denied => {
            let why = match isolated_here_or_beside(pool, ctx).await? {
                (true, _) => CLOSED,
                (false, true) if !skill_route(method, path) => BESIDE,
                (false, _) => match acts_as(path) {
                    // The router decodes the id, the lookup below would not.
                    Some(id) if id.contains('%') => ELSEWHERE,
                    Some(id) => return own_session(pool, machine, id).await,
                    None => return Ok(()),
                },
            };
            tracing::warn!(?machine, %method, path, "a machine's key was refused");
            return Err(AppError::forbidden(why));
        }
    };
    own_session(pool, machine, session).await
}

#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session))]
async fn own_session(pool: &PgPool, machine: Option<Uuid>, session: &str) -> Result<(), AppError> {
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
    // An id no table knows has nothing bound to it that could leak. One without a
    // machine is from before that was recorded.
    let foreign = if isolated { known } else { place.is_some() };
    if !foreign || place == machine {
        return Ok(());
    }
    let why = if machines_apart(pool, machine, place).await? { APART } else { ELSEWHERE };
    tracing::warn!(?machine, %session, "a machine's key named a session of another machine");
    Err(AppError::forbidden(why))
}

#[cfg(test)]
mod tests {
    use http::Method;

    use super::{MachineRoute, acts_as, machine_route, skill_route};

    #[test]
    fn only_plain_daemon_paths_are_open() {
        let (get, post) = (Method::GET, Method::POST);
        assert_eq!(machine_route(&get, "/api/v1/daemon/ws"), MachineRoute::Open);
        assert_eq!(
            machine_route(&get, "/api/v1/daemon/sessions/s-1/peers"),
            MachineRoute::Session("s-1")
        );
        assert_eq!(
            machine_route(&get, "/api/v1/daemon/sessions/s-1/blobs/abc"),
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
            (&post, "/api/v1/daemon/sessions/s-1/blobs/abc"),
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

    #[test]
    fn only_the_calls_about_skills_stay_open_beside_an_isolated_machine() {
        let (get, put) = (Method::GET, Method::PUT);
        for (method, path) in [
            (&get, "/api/v1/skills/index"),
            (&get, "/api/v1/skills/deploy"),
            (&put, "/api/v1/skills/deploy"),
        ] {
            assert!(skill_route(method, path), "{method} {path}");
        }
        for (method, path) in [
            (&Method::POST, "/api/v1/skills/deploy"),
            (&get, "/api/v1/skills"),
            (&get, "/api/v1/skills/a/b"),
            (&get, "/api/v1/skills/"),
            (&get, "/api/v1/skills/a%2Fb"),
            (&get, "/api/v1/sessions"),
        ] {
            assert!(!skill_route(method, path), "{method} {path}");
        }
    }
}
