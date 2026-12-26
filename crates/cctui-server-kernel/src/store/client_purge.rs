//! Which sessions of a client key may be deleted for good, and how far that is.
//!
//! What can be decided from rows alone is decided in the database
//! (`session_purge_blocker`), where `purge_session` asks the same again. Here is
//! the one question it cannot answer: whether every turn of the user was sent
//! by the key.

use std::collections::{HashMap, HashSet};

use cctui_proto::api::admin::{ClientKeyPurge, PurgeSession, PurgeState};
use cctui_proto::injected::{
    InjectedBlock, PREVIOUS_CONVERSATION, PREVIOUS_SESSIONS, SESSION_CONTEXT, split_injected,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

const FILE_LIST: &str = "Attached files:";
/// Folder names the daemon stages uploads under, before the session's own.
const STAGED: [&str; 2] = ["/cctui-uploads/", "/cctui/uploads/"];

fn digest(text: &str) -> Vec<u8> {
    Sha256::digest(text.trim()).to_vec()
}

/// The list of staged files the daemon puts under a prompt, taken off.
fn without_files<'a>(text: &'a str, session_id: &str) -> &'a str {
    let Some(at) = text.rfind(FILE_LIST) else { return text };
    let staged = |line: &str| {
        line.strip_prefix("- ").is_some_and(|path| {
            STAGED.iter().any(|root| path.contains(&format!("{root}{session_id}/")))
        })
    };
    let listed = text[at + FILE_LIST.len()..].trim();
    let alone = at == 0 || text[..at].ends_with('\n');
    if alone && !listed.is_empty() && listed.lines().all(staged) { &text[..at] } else { text }
}

const SIZE_WORDS: [&str; 9] =
    ["displayed", "at", "Multiply", "coordinates", "by", "to", "map", "original", "image"];

/// Lines Claude Code adds as the user's when it takes in a picture.
fn is_picture_note(text: &str, session_id: &str) -> bool {
    let note = |line: &str| {
        let Some(inner) = line.strip_prefix("[Image").and_then(|l| l.strip_suffix(']')) else {
            return false;
        };
        let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let source = inner.strip_prefix(": source: ").is_some_and(|path| {
            STAGED.iter().any(|root| {
                path.split_once(root).is_some_and(|(before, after)| {
                    !before.contains(char::is_whitespace)
                        && after
                            .strip_prefix(session_id)
                            .is_some_and(|name| name.starts_with('/') && !name[1..].contains('/'))
                })
            })
        });
        let size = inner.strip_prefix(": original ").is_some_and(|rest| {
            rest.split_whitespace().all(|word| {
                SIZE_WORDS.contains(&word.trim_end_matches([',', '.']))
                    || word.bytes().all(|b| b.is_ascii_digit() || b"x,.".contains(&b))
            })
        });
        inner.strip_prefix(" #").is_some_and(number) || source || size
    };
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty()).peekable();
    lines.peek().is_some() && lines.all(note)
}

/// Claude Code's word that a background task of this very session ended, which
/// it keeps as a turn of the user. Its own mark beside the text decides; on top
/// the text has to be that one block with nothing beside it, and the task's
/// output has to lie in the session's own folder.
fn is_task_note(turn: &Value, session_id: &str) -> bool {
    let word = |key: &str| turn.get(key).and_then(Value::as_str);
    let (Some("user"), Some("task-notification"), Some(text)) =
        (word("role"), word("origin"), word("text"))
    else {
        return false;
    };
    let block = text
        .trim()
        .strip_prefix("<task-notification>")
        .and_then(|t| t.strip_suffix("</task-notification>"))
        .filter(|t| !t.contains("task-notification>"));
    let field = |name: &str| {
        let (_, rest) = block?.split_once(&format!("<{name}>"))?;
        rest.split_once(&format!("</{name}>")).map(|(value, _)| value)
    };
    let (Some(task), Some(output)) = (field("task-id"), field("output-file")) else {
        return false;
    };
    !task.is_empty()
        && task.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
        && output.starts_with('/')
        && output.ends_with(&format!("/{session_id}/tasks/{task}.output"))
}

/// What the user said in a stored turn. `None`: it holds the words of somebody
/// else, or of nobody known.
fn said<'a>(text: &'a str, session_id: &str, first: bool) -> Option<&'a str> {
    let (blocks, prose) = split_injected(text);
    // One with attributes marks what a person spoke or dictated.
    let of_the_launch = |b: &InjectedBlock<'_>| match b.tag {
        SESSION_CONTEXT => b.attrs.is_empty(),
        tag => tag == PREVIOUS_CONVERSATION || tag == PREVIOUS_SESSIONS,
    };
    let ours = blocks.is_empty() || first && blocks.iter().all(of_the_launch);
    ours.then(|| without_files(prose, session_id))
}

/// Remember `text` as said by the key, before it is sent. A repeat under the
/// same `turn` is one message.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn record(
    exec: impl PgExecutor<'_>,
    session_id: &str,
    turn: Uuid,
    text: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO client_messages (session_id, turn, digest) VALUES ($1, $2, $3) \
         ON CONFLICT (session_id, turn) DO NOTHING",
    )
    .bind(session_id)
    .bind(turn)
    .bind(digest(text))
    .execute(exec)
    .await
    .map(drop)
}

/// The message was not sent. A record too many would hide the same words
/// written by a person; one too few only keeps the session.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn unsent(pool: &PgPool, session_id: &str, turn: Uuid) {
    let done = sqlx::query("DELETE FROM client_messages WHERE session_id = $1 AND turn = $2")
        .bind(session_id)
        .bind(turn)
        .execute(pool)
        .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "a message that was not sent stays recorded");
    }
}

/// Somebody other than the key had a hand in `session_id`: if it is a key's,
/// it is never deleted.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn touched(pool: &PgPool, session_id: &str) {
    let done = sqlx::query("UPDATE client_sessions SET person_at = now() WHERE session_id = $1")
        .bind(session_id)
        .execute(pool)
        .await;
    if let Err(e) = done {
        tracing::warn!(%session_id, error = %e, "a person's message is not noted");
    }
}

/// Hands the follow-up launched as `spawn_key` the message it was made for.
/// Without that message it counts as not recorded.
#[tracing::instrument(target = "otel", skip_all)]
pub(super) async fn carry_on(
    pool: &PgPool,
    spawn_key: &str,
    command_id: Uuid,
) -> Result<(), sqlx::Error> {
    let op: Option<(String, String)> = sqlx::query_as(
        "SELECT o.source_session_id, o.instruction FROM session_followup_ops o \
           JOIN client_sessions s ON s.session_id = $1 WHERE o.command_id = $2 LIMIT 1",
    )
    .bind(spawn_key)
    .bind(command_id)
    .fetch_optional(pool)
    .await?;
    let Some((source, instruction)) = op else { return Ok(()) };
    sqlx::query(
        "WITH last AS (SELECT session_id, turn FROM client_messages WHERE session_id = $2 \
                        ORDER BY sent_at DESC LIMIT 1), \
              moved AS (UPDATE client_messages m SET session_id = $1 FROM last \
                         WHERE m.session_id = last.session_id AND m.turn = last.turn \
                           AND m.digest = $3 RETURNING 1) \
         UPDATE client_sessions SET sends_recorded = TRUE \
          WHERE session_id = $1 AND EXISTS (SELECT 1 FROM moved) \
            AND EXISTS (SELECT 1 FROM client_sessions s WHERE s.session_id = $2 \
                         AND s.person_at IS NULL)",
    )
    .bind(spawn_key)
    .bind(source)
    .bind(digest(&instruction))
    .execute(pool)
    .await
    .map(drop)
}

/// Whether a turn of the user in `session_id` was not sent by the key, or
/// nobody can say. An answer to a question or a plan is a person's.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn has_foreign_turn(pool: &PgPool, session_id: &str) -> Result<bool, sqlx::Error> {
    let answered: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM stream_events WHERE session_id = $1 \
           AND event_type = 'tool_use' \
           AND payload->>'tool' IN ('AskUserQuestion', 'ExitPlanMode'))",
    )
    .bind(session_id)
    .fetch_one(pool)
    .await?;
    if answered {
        return Ok(true);
    }
    let sent: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT digest FROM client_messages WHERE session_id = $1")
            .bind(session_id)
            .fetch_all(pool)
            .await?;
    let turns: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM stream_events WHERE session_id = $1 AND event_type = 'message' \
           AND (COALESCE(payload->>'role', '') NOT IN \
                  ('assistant', 'assistant_thinking', 'assistant_redacted_thinking', \
                   'assistant_attachment', 'assistant_voice', 'turn_annotation', 'system_marker', \
                   'summary', 'context_reset', 'compact_summary') \
                OR payload ? 'queue_text' OR payload->>'marker' = 'queue-operation') ORDER BY id",
    )
    .bind(session_id)
    .fetch_all(pool)
    .await?;
    Ok(!all_sent(&sent, &turns, session_id))
}

fn all_sent(sent: &[Vec<u8>], turns: &[Value], session_id: &str) -> bool {
    let mut left: HashMap<&[u8], usize> = HashMap::new();
    for one in sent {
        *left.entry(one).or_default() += 1;
    }
    let mut known: HashSet<Vec<u8>> = sent.iter().cloned().collect();
    let notes = turns.iter().filter(|turn| is_task_note(turn, session_id));
    known.extend(notes.filter_map(|turn| turn.get("text")?.as_str()).map(digest));
    let mut first = true;
    turns.iter().all(|turn| {
        let text = |key: &str| turn.get(key).and_then(Value::as_str);
        if text("role") != Some("user") {
            // A queued message comes as a turn once it is taken; here it only
            // has to be one of those. The line that it was taken has no words.
            return text("queue_text").is_some_and(|t| {
                known.contains(&digest(t)) || t.is_empty() && text("operation") == Some("dequeued")
            });
        }
        let Some(body) = text("text") else { return false };
        if is_picture_note(body, session_id) || is_task_note(turn, session_id) {
            return true;
        }
        let Some(said) = said(body, session_id, std::mem::take(&mut first)) else { return false };
        match left.get_mut(digest(said).as_slice()) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        }
    })
}

/// Whether the machine may be deleting the files of `session_id` right now, or
/// has: a message would reach a session without its conversation.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session_id))]
pub async fn under_way(exec: impl PgExecutor<'_>, session_id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM session_purges WHERE session_id = $1 \
           AND (state = 'machine_done' \
                OR state = 'asked' AND sent_at > now() - make_interval(secs => $2)))",
    )
    .bind(session_id)
    .bind(f64::from(COMMAND_SECS))
    .fetch_one(exec)
    .await
}

/// How long a machine is asked before it is said to be silent.
const SILENT_DAYS: i32 = 7;
const LISTED: usize = 500;

#[derive(sqlx::FromRow)]
struct Surveyed {
    session_id: String,
    name: Option<String>,
    last_activity: DateTime<Utc>,
    messages: i64,
    pictures: i64,
    blocker: Option<String>,
    offspring: Vec<String>,
    old_daemon: bool,
    state: Option<String>,
    reason: Option<String>,
    first_asked_at: Option<DateTime<Utc>>,
    silent: bool,
}

const SURVEY_SQL: &str = "SELECT s.id AS session_id, s.session_name AS name, \
        session_last_activity(s.id) AS last_activity, \
        (SELECT count(*) FROM stream_events e \
          WHERE e.session_id = s.id AND e.event_type = 'message') AS messages, \
        (SELECT count(*) FROM session_images i WHERE i.session_id = s.id) \
          + (SELECT count(*) FROM session_blob_links l WHERE l.session_id = s.id) AS pictures, \
        session_purge_blocker(s.id) AS blocker, \
        ARRAY(SELECT session_offspring(s.id)) AS offspring, \
        m.session_purge IS NOT TRUE AS old_daemon, \
        p.state, p.reason, p.first_asked_at, \
        COALESCE(p.state = 'asked' AND p.first_asked_at < now() - make_interval(days => $2), FALSE) \
          AS silent \
     FROM client_sessions cs \
     JOIN client_keys c ON c.key_id = cs.key_id \
     JOIN sessions s ON s.id = cs.session_id \
     LEFT JOIN machines m ON m.id = c.machine_id \
     LEFT JOIN session_purges p ON p.session_id = cs.session_id \
    WHERE cs.key_id = $1 ORDER BY last_activity DESC, s.id";

/// What would be deleted of the sessions of `key_id` now, and what stays and
/// why. Deletes nothing. `None`: `owner` has no such key.
#[tracing::instrument(target = "otel", skip_all, fields(key_id = %key_id))]
pub async fn survey(
    pool: &PgPool,
    owner: Uuid,
    key_id: Uuid,
) -> Result<Option<ClientKeyPurge>, sqlx::Error> {
    type Key = (Option<i32>, Option<DateTime<Utc>>, Option<DateTime<Utc>>);
    let key: Option<Key> = sqlx::query_as(
        "SELECT c.delete_after_hours, c.purge_changed_at, c.purge_armed_at FROM client_keys c \
           JOIN auth_keys k ON k.id = c.key_id WHERE c.key_id = $1 AND k.user_id = $2",
    )
    .bind(key_id)
    .bind(owner)
    .fetch_optional(pool)
    .await?;
    let Some((hours, changed_at, confirmed_at)) = key else { return Ok(None) };
    let rows: Vec<Surveyed> =
        sqlx::query_as(SURVEY_SQL).bind(key_id).bind(SILENT_DAYS).fetch_all(pool).await?;

    let mut why: HashMap<String, Option<String>> = HashMap::with_capacity(rows.len());
    for row in &rows {
        // Without the confirmation the list says what would go with it.
        let mut reason = row.blocker.clone().filter(|b| b != "not_confirmed");
        if reason.is_none() && row.state.as_deref() == Some("kept") {
            reason = Some(row.reason.clone().unwrap_or_else(|| "unknown".to_owned()));
        }
        if reason.is_none() && row.old_daemon {
            reason = Some("old_daemon".to_owned());
        }
        if reason.is_none() && has_foreign_turn(pool, &row.session_id).await? {
            reason = Some("person_wrote".to_owned());
        }
        why.insert(row.session_id.clone(), reason);
    }
    keep_with_offspring(&rows, &mut why);

    let mut out = ClientKeyPurge {
        delete_after_hours: hours.and_then(|h| u32::try_from(h).ok()),
        changed_at,
        confirmed_at,
        due: 0,
        deleting: 0,
        silent: 0,
        kept: 0,
        sessions: Vec::new(),
    };
    for row in rows {
        let reason = why.remove(&row.session_id).flatten();
        let asked = matches!(row.state.as_deref(), Some("asked" | "machine_done"));
        let (state, count) = match (&reason, asked) {
            (Some(_), _) => (PurgeState::Kept, &mut out.kept),
            (None, true) if row.silent => (PurgeState::Silent, &mut out.silent),
            (None, true) => (PurgeState::Deleting, &mut out.deleting),
            (None, false) => (PurgeState::Due, &mut out.due),
        };
        *count += 1;
        if out.sessions.len() < LISTED {
            let small = |n: i64| u32::try_from(n).unwrap_or(u32::MAX);
            out.sessions.push(PurgeSession {
                session_id: row.session_id,
                name: row.name,
                state,
                reason,
                last_activity: row.last_activity,
                messages: small(row.messages),
                pictures: small(row.pictures),
                asked_at: row.first_asked_at.filter(|_| asked),
            });
        }
    }
    Ok(Some(out))
}

/// A session stays as long as one that came out of it does.
fn keep_with_offspring(rows: &[Surveyed], why: &mut HashMap<String, Option<String>>) {
    loop {
        let staying: Vec<&str> = {
            let goes: HashSet<&str> =
                why.iter().filter(|(_, w)| w.is_none()).map(|(id, _)| id.as_str()).collect();
            rows.iter()
                .filter(|r| goes.contains(r.session_id.as_str()))
                .filter(|r| r.offspring.iter().any(|o| !goes.contains(o.as_str())))
                .map(|r| r.session_id.as_str())
                .collect()
        };
        if staying.is_empty() {
            return;
        }
        for id in staying {
            why.insert(id.to_owned(), Some("offspring".to_owned()));
        }
    }
}

/// How long a daemon may begin a deletion after it was sent.
pub const COMMAND_SECS: u32 = 120;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ID: &str = "0b7e1c5e-1111-4222-8333-444455556666";

    fn sent(texts: &[&str]) -> Vec<Vec<u8>> {
        texts.iter().map(|t| digest(t)).collect()
    }

    fn user(text: &str) -> Value {
        json!({ "role": "user", "text": text, "meta": false })
    }

    #[test]
    fn every_turn_has_to_be_one_the_key_sent() {
        let ok = |s: &[&str], t: &[Value]| all_sent(&sent(s), t, ID);
        assert!(ok(&["hello", "go on"], &[user("hello"), user("go on\n")]));
        assert!(ok(&["hello"], &[]), "a message that is not there yet hides nothing");
        assert!(!ok(&["hello"], &[user("hello"), user("and mine")]));
        assert!(!ok(&["yes"], &[user("yes"), user("yes")]), "once sent, twice said");
        assert!(!ok(&["hello"], &[json!({ "role": "user" })]), "a turn without words");
        assert!(!ok(&["hello"], &[json!({ "text": "hello" })]), "a turn of nobody");
        let task = "<task-notification>\n<status>completed</status>\n</task-notification>";
        assert!(!ok(&["hello"], &[user("hello"), user(task)]), "nobody can say whose that is");
    }

    const TASK: &str = "task-notification";

    fn note(id: &str, task: &str) -> String {
        format!(
            "<task-notification>\n<task-id>{task}</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n\
             <output-file>/tmp/claude-1000/-w/{id}/tasks/b3.output</output-file>\n\
             <status>completed</status>\n</task-notification>"
        )
    }

    fn marked(text: &str, origin: &str) -> Value {
        json!({ "role": "user", "text": text, "meta": true, "origin": origin })
    }

    fn queue(operation: &str, text: &str) -> Value {
        json!({ "role": "system_marker", "marker": "queue-operation",
                "operation": operation, "queue_text": text })
    }

    #[test]
    fn a_task_of_the_session_itself_reports_without_a_person() {
        let ok = |more: &[Value]| {
            let turns: Vec<Value> =
                std::iter::once(user("hello")).chain(more.iter().cloned()).collect();
            all_sent(&sent(&["hello"]), &turns, ID)
        };
        let own = note(ID, "b3");
        assert!(ok(&[marked(&own, TASK)]));
        assert!(ok(&[queue("queued", &own), queue("dequeued", ""), marked(&own, TASK)]));
        assert!(!ok(&[queue("queued", &own)]), "a queued note without its turn has no mark");
        assert!(!ok(&[queue("queued", "")]), "something was queued, and nobody knows what");
        assert!(!ok(&[queue("queued", &own), marked("and mine", "human")]));
    }

    #[test]
    fn what_only_looks_like_a_task_note_keeps_the_session() {
        let own = note(ID, "b3");
        let foreign = note("0b7e1c5e-1111-4222-8333-444455556667", "b3");
        let kept = |turn: Value| !all_sent(&sent(&["hello"]), &[user("hello"), turn], ID);
        for pasted in [&own, &foreign] {
            assert!(kept(user(pasted)), "a person pasted it: no mark");
            assert!(kept(marked(pasted, "human")), "a person pasted it: their mark");
        }
        assert!(kept(marked(&own, "task-notification-2")), "an unknown mark");
        let files = format!("Attached files:\n- /tmp/cctui-uploads/{ID}/a.png");
        for text in [
            format!("{own} yes"),
            format!("yes\n{own}"),
            format!("{own}\nyes\n{own}"),
            format!("{own}\n\n{files}"),
            format!("[Image #1]{own}"),
            format!("{own}\n[Image: source: /tmp/cctui-uploads/{ID}/a.png]"),
            foreign,
            note(ID, "b4"),
            note(ID, "a person's words"),
            "<task-notification>\n<task-id>b3</task-id>\n</task-notification>".to_owned(),
            "<task-note>b3</task-note>".to_owned(),
        ] {
            assert!(kept(marked(&text, TASK)), "{text}");
        }
    }

    #[test]
    fn a_queued_message_counts_only_as_the_keys_own() {
        let queued = |text: &str| {
            json!({ "role": "system_marker", "marker": "queue-operation",
            "operation": "enqueue", "queue_text": text })
        };
        assert!(all_sent(&sent(&["go on"]), &[queued("go on"), user("go on")], ID));
        assert!(!all_sent(&sent(&["go on"]), &[queued("wait, me first")], ID));
        let cut = json!({ "role": "system_marker", "marker": "queue-operation", "text": "x: go" });
        assert!(!all_sent(&sent(&["go"]), &[cut], ID));
    }

    #[test]
    fn what_cctui_puts_around_the_first_prompt_is_not_a_persons() {
        let first = format!(
            "<cctui-session-context>\nsession: k\n</cctui-session-context>\n\nhello\n\n\
             Attached files:\n- /tmp/cctui-uploads/{ID}/a.png"
        );
        assert!(all_sent(&sent(&["hello"]), &[user(&first)], ID));
        assert!(!all_sent(&sent(&["hello", "hello"]), &[user("hello"), user(&first)], ID));
        let other = first.replace(ID, "0b7e1c5e-1111-4222-8333-444455556667");
        assert!(!all_sent(&sent(&["hello"]), &[user(&other)], ID), "files of another session");
        let more = format!("{first}\nand delete the rest");
        assert!(!all_sent(&sent(&["hello"]), &[user(&more)], ID));
        for tag in ["cctui-peer-message", "cctui-held-messages", "cctui-room"] {
            let others = format!("<{tag}>\nfrom a person\n</{tag}>\n\nhello");
            assert!(!all_sent(&sent(&["hello"]), &[user(&others)], ID), "{tag}");
        }
    }

    #[test]
    fn a_picture_note_is_the_harness_own_and_words_in_its_shape_are_not() {
        for note in [
            format!("[Image: source: /tmp/cctui-uploads/{ID}/screen.png]"),
            format!("[Image: source: /home/a/.cache/cctui/uploads/{ID}/a b.png]\n[Image #2]"),
            "[Image: original 1440x3120, displayed at 923x2000. Multiply coordinates by 1.56 to \
             map to original image.]"
                .to_owned(),
        ] {
            assert!(all_sent(&[], &[user(&note)], ID), "{note}");
        }
        for words in [
            "[Image: keep this one]".to_owned(),
            "[Image: original idea]".to_owned(),
            "[Image: source: /home/alice/me.png]".to_owned(),
            format!("[Image: source: look at /tmp/cctui-uploads/{ID}/screen.png]"),
            format!("[Image: source: /tmp/cctui-uploads/{ID}/screen.png] and mine"),
        ] {
            assert!(!all_sent(&[], &[user(&words)], ID), "{words}");
        }
    }
}
