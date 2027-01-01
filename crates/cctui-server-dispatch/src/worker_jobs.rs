//! Worker jobs that were lost and need the user, and those waiting for room.
//!
//! An item is the dispatch record itself, so there is one per job however many
//! servers sweep. It closes when it is dismissed, run again, or when its
//! trigger starts the same job once more.

use std::collections::HashMap;

use cctui_proto::api::worker_jobs::{
    LostWorkerJob, NoRoom, RoomWait, WaitingWorkerJob, WorkerJobEnd, WorkerJobProgress, WorkerJobs,
};
use cctui_proto::api::{FailedDispatch, FailedDispatchReason};
use cctui_server_kernel::events::kind::SESSION_KILLED;
use uuid::Uuid;

use crate::store::dispatch_records::{self as records, Listing, SESSION_FAILURES};

#[derive(sqlx::FromRow)]
struct Fate {
    session_id: String,
    has_session: bool,
    /// Its session went on or ended well after the record failed, a person
    /// stopped it, or it was started again.
    settled: bool,
    ran_secs: Option<i64>,
}

const FATES_SQL: &str = concat!(
    "SELECT r.session_id, s.id IS NOT NULL AS has_session, \
            ((s.id IS NOT NULL AND NOT (COALESCE(s.end_reason, '') = ANY($2))) \
             OR EXISTS (SELECT 1 FROM events e \
                     WHERE e.session_id = r.session_id AND e.kind = $3) OR ",
    records::run_again_since!("r"),
    ") AS settled, \
            EXTRACT(EPOCH FROM s.ended_at - COALESCE(r.started_at, r.created_at))::bigint \
              AS ran_secs \
     FROM dispatch_records r LEFT JOIN sessions s ON s.id = r.session_id \
     WHERE r.session_id = ANY($1)"
);

fn end_of(failed: &FailedDispatch, has_session: bool) -> WorkerJobEnd {
    let detail = failed.detail.as_deref().unwrap_or_default();
    if NoRoom::names(detail) {
        return WorkerJobEnd::NoRoom;
    }
    if failed.reason == FailedDispatchReason::OomKilled {
        return WorkerJobEnd::OutOfMemory;
    }
    if detail.starts_with("Evicted") {
        return WorkerJobEnd::Evicted;
    }
    if !has_session || failed.reason != FailedDispatchReason::Crashed {
        return WorkerJobEnd::NeverStarted;
    }
    if detail.contains("deadline") {
        return WorkerJobEnd::OutOfTime;
    }
    let exit = failed.worker_exit.as_ref();
    if exit.is_some_and(|e| matches!(e.exit_code, Some(137 | 143)) || e.signal.is_some()) {
        return WorkerJobEnd::Killed;
    }
    WorkerJobEnd::Crashed
}

/// Whether a shell command pushes, and whether it posts somewhere.
fn effects_of(command: &str) -> (bool, bool) {
    let joined = command.replace("\\\n", " ");
    let mutation = joined.contains("mutation");
    let (mut pushed, mut posted) = (false, false);
    for part in joined.split(['\n', ';', '|', '&']) {
        let words: Vec<&str> = part
            .split(|c: char| c.is_whitespace() || "\"'`(),[]".contains(c))
            .filter(|word| !word.is_empty())
            .collect();
        for (at, word) in words.iter().enumerate() {
            let rest = &words[at + 1..];
            match word.rsplit('/').next().unwrap_or(word) {
                "git" => pushed |= git_pushes(rest),
                "gh" => posted |= gh_posts(rest, mutation),
                "yt" | "scli" => posted |= rest.first() == Some(&"write"),
                _ => {}
            }
        }
    }
    (pushed, posted)
}

fn git_pushes(args: &[&str]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match *arg {
            "-C" | "-c" => drop(args.next()),
            flag if flag.starts_with('-') => {}
            verb => return verb == "push" && !args.any(|a| matches!(*a, "--dry-run" | "-n")),
        }
    }
    false
}

fn gh_posts(args: &[&str], mutation: bool) -> bool {
    const VERBS: [&str; 7] = ["comment", "review", "create", "edit", "merge", "close", "reopen"];
    match args {
        ["pr" | "issue" | "release", verb, ..] => VERBS.contains(verb),
        ["api", rest @ ..] => {
            if rest.contains(&"graphql") {
                return mutation;
            }
            let method = rest.iter().enumerate().find_map(|(at, arg)| match *arg {
                "-X" | "--method" => rest.get(at + 1).copied(),
                _ => arg.strip_prefix("--method=").or_else(|| arg.strip_prefix("-X")),
            });
            method.map_or_else(
                || {
                    rest.iter().any(|a| {
                        matches!(*a, "-f" | "-F" | "--field" | "--raw-field" | "--input")
                            || a.starts_with("--input=")
                    })
                },
                |method| !method.eq_ignore_ascii_case("GET"),
            )
        }
        _ => false,
    }
}

/// What the log of the session and its subagents shows it did. A command that
/// was still running when the worker died counts: it may have gone through.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
async fn progress(pool: &sqlx::PgPool, session_id: &str) -> sqlx::Result<WorkerJobProgress> {
    let mut tree = vec![session_id.to_owned()];
    let nested = cctui_server_kernel::store::sessions::descendants(pool, session_id).await?;
    tree.extend(nested.into_iter().map(|child| child.id));
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM stream_events \
                         WHERE session_id = ANY($1) AND event_type = 'tool_use')",
    )
    .bind(&tree)
    .fetch_one(pool)
    .await?;
    let commands: Vec<String> = sqlx::query_scalar(
        "WITH called AS ( \
             SELECT session_id, payload->>'id' AS id, \
                    COALESCE(payload->'input'->>'command', payload->'input'->>'cmd') AS command \
               FROM stream_events \
              WHERE session_id = ANY($1) AND event_type = 'tool_use' \
                AND payload->>'kind' IS DISTINCT FROM 'tool_result') \
         SELECT c.command FROM called c \
          WHERE c.command ~ '(push|gh |write)' \
            AND NOT EXISTS (SELECT 1 FROM stream_events e \
                             WHERE e.session_id = c.session_id AND e.event_type = 'tool_use' \
                               AND e.payload->>'kind' = 'tool_result' \
                               AND e.payload->>'tool_use_id' = c.id \
                               AND e.payload->>'is_error' = 'true')",
    )
    .bind(&tree)
    .fetch_all(pool)
    .await?;
    let (pushed, posted) = commands
        .iter()
        .map(|command| effects_of(command))
        .fold((false, false), |seen, now| (seen.0 || now.0, seen.1 || now.1));
    Ok(WorkerJobProgress { pushed, posted, known })
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %viewer, owner = ?owner))]
async fn needs_you(
    pool: &sqlx::PgPool,
    viewer: Uuid,
    owner: Option<Uuid>,
) -> sqlx::Result<Vec<LostWorkerJob>> {
    let listing = Listing { owner, viewer: Some(viewer), include_dismissed: false };
    // A refused dispatch never became a job: its caller got the refusal.
    let failed: Vec<FailedDispatch> = crate::execution_failures::list(pool, listing)
        .await?
        .into_iter()
        .filter(|f| f.reason != FailedDispatchReason::Refused)
        .collect();
    let ids: Vec<&str> = failed.iter().map(|f| f.session_id.as_str()).collect();
    let fates: HashMap<String, Fate> = sqlx::query_as::<_, Fate>(FATES_SQL)
        .bind(ids)
        .bind(SESSION_FAILURES)
        .bind(SESSION_KILLED)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|fate| (fate.session_id.clone(), fate))
        .collect();
    let mut lost = Vec::new();
    for f in failed {
        let Some(fate) = fates.get(&f.session_id) else { continue };
        if fate.settled {
            continue;
        }
        let no_room = f.detail.as_deref().and_then(|d| d.parse::<NoRoom>().ok());
        lost.push(LostWorkerJob {
            end: end_of(&f, fate.has_session),
            progress: if fate.has_session {
                progress(pool, &f.session_id).await?
            } else {
                WorkerJobProgress { known: true, ..Default::default() }
            },
            after_secs: no_room.as_ref().map(|n| n.minutes * 60).or(fate.ran_secs),
            rooms: no_room.map(|n| n.rooms).unwrap_or_default(),
            has_session: fate.has_session,
            session_id: f.session_id,
            name: f.name,
            repo: f.repo,
            detail: f.detail,
            dispatched_at: f.dispatched_at,
            rerun_blocked: f.rerun_blocked,
        });
    }
    Ok(lost)
}

#[tracing::instrument(target = "otel", skip_all, fields(user_id = %viewer, owner = ?owner))]
pub async fn list(
    pool: &sqlx::PgPool,
    viewer: Uuid,
    owner: Option<Uuid>,
) -> sqlx::Result<WorkerJobs> {
    let waiting = records::waiting_for_room(pool, owner)
        .await?
        .into_iter()
        .filter_map(|(session_id, name, repo, detail)| {
            let RoomWait { rooms, since } = detail.parse().ok()?;
            Some(WaitingWorkerJob { session_id, name, repo, rooms, since })
        })
        .collect();
    Ok(WorkerJobs { needs_you: needs_you(pool, viewer, owner).await?, waiting })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_told_by_what_it_sends_out() {
        for (command, want) in [
            ("git push --force-with-lease", (true, false)),
            ("cd /work && git -C repo -c a=b push origin HEAD 2>&1 | tail -3", (true, false)),
            ("git push --dry-run", (false, false)),
            ("git log --oneline | grep push", (false, false)),
            ("git stash push", (false, false)),
            ("bash -lc 'git push'", (true, false)),
            (r#"["bash","-lc","git push"]"#, (true, false)),
            (r#"["git","push"]"#, (true, false)),
            ("url=$(gh pr create --fill)", (false, true)),
            ("gh pr comment 7 --body-file a.md", (false, true)),
            ("gh pr view 7 --json title", (false, false)),
            ("gh pr checks 7 && gh pr edit 7 --add-label x", (false, true)),
            ("gh api repos/acme/widgets/pulls/7/comments", (false, false)),
            ("gh api -X GET search/issues -f q=x", (false, false)),
            ("gh api \\\n  --method POST \\\n repos/acme/widgets/pulls/7/reviews", (false, true)),
            ("gh api repos/acme/widgets/issues/7/comments -f body=done", (false, true)),
            ("gh api graphql -f query='query { viewer { login } }'", (false, false)),
            ("gh api graphql -f query='mutation { addComment }'", (false, true)),
            ("yt read issue show ABC-1", (false, false)),
            ("yt write comment ABC-1 hi", (false, true)),
            ("git commit -m x; git push; gh pr create --fill", (true, true)),
        ] {
            assert_eq!(effects_of(command), want, "{command}");
        }
    }
}
