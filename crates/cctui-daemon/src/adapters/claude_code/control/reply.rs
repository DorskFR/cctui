use super::{AdapterEvent, Driver, json, socket, transcript};
use crate::adapters::StatusFields;
use cctui_proto::adapter::PermissionMode;

mod past_line;

/// How long Claude Code may take to show it took a spoken multiline reply on
/// its own before the Enter-driven submit takes over.
const TAKEN_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);
const TAKEN_POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// How long a message may stand in the input line before the session's timeline says so.
const STANDS_LONG: std::time::Duration = std::time::Duration::from_mins(1);
const STANDS_LONG_TEXT: &str = "Not taken yet: the last message still stands in Claude Code's \
     input line. cctui presses Enter again until it is taken, unless a question is open there.";
const ENDED_TEXT: &str = "Not taken: the session ended while the last message stood in Claude \
     Code's input line.";
const QUESTION_TEXT: &str = "Not taken yet: Claude Code asks something in its terminal, and the \
     last message waits for the answer.";
const OUT_OF_SIGHT_TEXT: &str = "cctui cannot see whether the last message was taken. Look into \
     the terminal before you send it again.";

const NOT_BACK_TEXT: &str = "Not delivered: the session was restarting and did not come back in \
     time. Send the last message again.";

pub(super) const NOT_HERE_TEXT: &str = "Not delivered: this session cannot go on, because its \
     conversation is no longer on the machine. Start a follow-up and send the last message there.";

const NOT_STARTED_TEXT: &str = "Not delivered: the session could not be started again. Send the \
     last message again.";

/// How long a message waits for a worker that Claude Code is starting again.
const COMES_BACK: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 600 } else { 120_000 });

/// The worker died and Claude Code starts it again. What it refuses until then never arrives, so
/// sending it once more cannot deliver it twice.
fn is_restarting(err: &anyhow::Error) -> bool {
    err.to_string().starts_with("daemon op failed: ERESPAWNING")
}

/// The worker ended with the message still in its input line.
#[derive(Debug, thiserror::Error)]
#[error("message not sent: the session ended while it stood in the input line")]
pub(super) struct NotTaken;

/// The worker did not come back, and nothing was typed.
#[derive(Debug, thiserror::Error)]
#[error("message not sent: the session was restarting and did not come back in time")]
pub(super) struct NotBack;

/// Whether `job` sits on an open `AskUserQuestion` form. Without hooks such a
/// form is invisible to cctui except through the roster.
pub(super) fn asking(job: &super::LiveSnapshot) -> bool {
    !job.dying
        && job.tempo.as_deref() == Some("blocked")
        && job.needs.as_deref().is_some_and(is_question)
}

/// Claude Code's `needs` for an open `AskUserQuestion` form: `answer: <question>
/// (<options>)`, or `answer question` when it has no text.
fn is_question(needs: &str) -> bool {
    let needs = needs.trim();
    needs == "answer question" || needs.starts_with("answer:")
}

/// Whether `short`'s live roster entry still shows a question form. Checked
/// before an ESC, which would abort the turn if the form already closed.
async fn still_asking(sock: &std::path::Path, short: &str) -> bool {
    listed(sock, short, asking).await
}

/// Whether the dialog a card stands for is still in the terminal. The card can outlive it: one
/// answered or closed there fires no hook every time, and a key meant for it would then approve
/// the next prompt, or an ESC stop claude's work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Up,
    Gone,
    /// The screen shows neither it nor that claude went on.
    Unseen,
}

/// Nothing was typed; the card stays.
#[derive(Debug, thiserror::Error)]
#[error("answer not sent: the terminal does not show this question right now, try again")]
struct NotSeen;

/// Looks for the dialog of `asked`, or of any question where its words are not known.
async fn dialog(sock: &std::path::Path, short: &str, asked: Option<&serde_json::Value>) -> Dialog {
    let plan = asked.is_some_and(is_plan);
    let needs = waits_on(sock, short).await.unwrap_or_default();
    let needs = needs.trim();
    if if plan { needs == PLAN_NEEDS } else { is_question(needs) } {
        return Dialog::Up;
    }
    if !needs.is_empty() {
        return Dialog::Gone;
    }
    // The roster is behind the screen, or says nothing at all. A card can also be ahead of it: only
    // the second look without a menu counts.
    for last in [false, true] {
        match socket::menu_seen(sock, short).await {
            Some(None) if last => break,
            Some(None) => tokio::time::sleep(SECOND_LOOK).await,
            Some(Some(menu)) if asked.is_none_or(|asked| shows(&menu, asked)) => return Dialog::Up,
            None | Some(Some(_)) => return Dialog::Unseen,
        }
    }
    Dialog::Gone
}

const SECOND_LOOK: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 20 } else { 500 });

/// Claude Code's `needs` for its plan dialog.
const PLAN_NEEDS: &str = "approve plan";

fn is_plan(questions: &serde_json::Value) -> bool {
    *questions == super::super::plan_form_questions()
}

/// Whether `menu` is the dialog of `asked`. By its question, not its options: a permission prompt
/// has a "1. Yes" too. The words are placed by cursor moves, so their spaces may be missing.
fn shows(menu: &str, asked: &serde_json::Value) -> bool {
    let tight = |text: &str| {
        text.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase()
    };
    let menu = tight(menu);
    if is_plan(asked) {
        return menu.contains("tellclaudewhattochange") || menu.contains("keepplanning");
    }
    // The beginning of a question longer than the screen has scrolled away.
    let question: Vec<char> =
        asked[0]["question"].as_str().map(tight).unwrap_or_default().chars().collect();
    let begin: String = question.iter().take(24).collect();
    let end: String = question.iter().skip(question.len().saturating_sub(24)).collect();
    !begin.is_empty() && (menu.contains(&begin) || menu.contains(&end))
}

/// What `short` is blocked on, by its live roster entry.
async fn waits_on(sock: &std::path::Path, short: &str) -> Option<String> {
    let list = json!({"proto": 1, "op": "list"});
    let resp = socket::call::<super::ListResponse>(sock, &list).await.ok()?;
    let job = resp.jobs.into_iter().find(|j| j.short == short)?;
    (!job.dying && job.tempo.as_deref() == Some("blocked")).then_some(job.needs).flatten()
}

/// Whether `short`'s live roster entry still waits on the tool prompt `needs`.
/// The last poll may be two seconds old, and the next prompt already up.
pub(super) async fn still_needs(sock: &std::path::Path, short: &str, needs: &str) -> bool {
    listed(sock, short, |job| {
        job.tempo.as_deref() == Some("blocked")
            && job.needs.as_deref().is_some_and(|n| n.trim() == needs)
    })
    .await
}

async fn listed(
    sock: &std::path::Path,
    short: &str,
    fits: impl Fn(&super::LiveSnapshot) -> bool + Send,
) -> bool {
    let list = json!({"proto": 1, "op": "list"});
    socket::call::<super::ListResponse>(sock, &list)
        .await
        .is_ok_and(|resp| resp.jobs.iter().any(|j| j.short == short && fits(j)))
}

impl Driver {
    /// A deferred recovery lets the reply through; a failed one ends the
    /// session with its reason, so the turn is never dropped silently.
    pub(super) async fn recover_auth_for_reply(
        &self,
        sock: &std::path::Path,
        local_id: &str,
        env: &std::collections::BTreeMap<String, String>,
        requested: bool,
    ) -> anyhow::Result<()> {
        if !requested && !self.held_token_revoked(local_id, env).await {
            return Ok(());
        }
        match self.recover_gateway_auth(sock, local_id, env).await {
            Ok(()) => Ok(()),
            Err(err) if err.is::<RecoveryDeferred>() => {
                tracing::info!(%local_id, %err, "auth recovery deferred; delivering the reply");
                Ok(())
            }
            Err(err) => {
                tracing::warn!(%local_id, %err, "auth recovery failed");
                let detail = format!(
                    "the session token was revoked and cctui could not restart the worker with a \
                     fresh one: {err:#}. Resume the session to continue."
                );
                let reason = super::EndReason::Crashed { detail };
                let ended = AdapterEvent::SessionEnded { local_id: local_id.to_owned(), reason };
                let _ = self.events.send(ended).await;
                Err(err)
            }
        }
    }

    /// Repair only the idle worker named by a recovery request. Resolve its
    /// durable gateway binding BEFORE stopping it, then resume the same saved
    /// conversation. Never delete job metadata or emit a terminal session event.
    pub(super) async fn recover_gateway_auth(
        &self,
        sock: &std::path::Path,
        local_id: &str,
        hint: &std::collections::BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        let short = self.resolve_short_for_removal(local_id)?;
        if !self.auth_recovery_quiescent(&short) {
            return Err(RecoveryDeferred("worker is busy").into());
        }
        let (cwd, session_id) = self.recovery_identity(&short, local_id)?;
        // Resolved once: both tail checks must read the same file.
        let path = self.recovery_transcript_path(&short, &cwd, &session_id);
        let failed_at_tail = tail_has_gateway_auth_error(&path).unwrap_or(false);
        if !failed_at_tail && !self.held_token_revoked(local_id, hint).await {
            return Err(RecoveryDeferred(
                "transcript has advanced beyond the authentication failure",
            )
            .into());
        }
        let launch = self.resolve_launch_env(local_id, hint).await?;
        anyhow::ensure!(
            valid_recovery_env(&launch.env),
            "auth recovery refused: no complete gateway credential"
        );
        // Recheck after the server round-trip; a user may have resumed meanwhile.
        let progressed = failed_at_tail && !tail_has_gateway_auth_error(&path).unwrap_or(false);
        if !self.auth_recovery_quiescent(&short) || progressed {
            return Err(RecoveryDeferred("worker made progress").into());
        }
        self.remover().stop_worker(sock, &short).await;
        anyhow::ensure!(
            super::removal::Remover::await_worker_exit(sock, &short).await,
            "auth recovery aborted: old worker did not exit"
        );
        self.resume_worker(sock, &short, local_id, Some(&session_id), Some(&cwd), &launch.env)
            .await?;
        tracing::info!(%local_id, "recovered gateway authentication in a fresh worker");
        Ok(())
    }

    /// `(cwd, transcript session id)` of the worker to resume: its `state.json`,
    /// else the transcript this daemon tails for it, else the session's own
    /// transcript. A spare-served worker may have no `state.json`.
    fn recovery_identity(&self, short: &str, local_id: &str) -> anyhow::Result<(String, String)> {
        let st = super::StateJson::read(&self.cfg.jobs_root, short);
        let saved = st.as_ref().and_then(|st| {
            let session = st.resume_session_id.as_deref().or(st.session_id.as_deref())?;
            Some((st.cwd.clone()?, session.to_owned()))
        });
        if let Some(saved) = saved {
            return Ok(saved);
        }
        if let Some(loc) = self.transcript_locations.get(short).filter(|loc| loc.path.exists()) {
            return Ok((loc.cwd.clone(), loc.offset_key.clone()));
        }
        transcript::newest_transcript_for_session(&self.cfg.projects_root, local_id)
            .and_then(|path| transcript_cwd(&path))
            .map(|cwd| (cwd, local_id.to_owned()))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "auth recovery: worker {short} has no saved job identity (no state.json, no \
                     transcript for {local_id})"
                )
            })
    }

    /// Whether the server reports the token `local_id`'s worker runs with as
    /// revoked, while `env` carries a different, complete credential. An
    /// unreachable server or an unknown held token answers `false`.
    async fn held_token_revoked(
        &self,
        local_id: &str,
        env: &std::collections::BTreeMap<String, String>,
    ) -> bool {
        let (Some(server), Some(key)) = (self.server.as_ref(), self.machine_key.as_deref()) else {
            return false;
        };
        let Ok(short) = self.resolve_short_for_removal(local_id) else { return false };
        let Some(held) = held_gateway_token(&short) else { return false };
        if !valid_recovery_env(env)
            || env.get("ANTHROPIC_AUTH_TOKEN").is_some_and(|fresh| *fresh == held)
        {
            return false;
        }
        let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(held.as_bytes()));
        match server.session_token_valid(key, local_id, &hash).await {
            Ok(resp) => !resp.valid,
            Err(err) => {
                tracing::debug!(%local_id, %err, "token validity unknown");
                false
            }
        }
    }

    /// The live transcript of the worker being repaired. `EnterWorktree`
    /// relocates it under the worktree's project slug, so the launch-cwd path
    /// may not exist: prefer the pinned tail location for this session, then
    /// the newest file for the session id across project dirs, and only then
    /// the path derived from the launch cwd.
    fn recovery_transcript_path(
        &self,
        short: &str,
        cwd: &str,
        session_id: &str,
    ) -> std::path::PathBuf {
        if let Some(loc) = self
            .transcript_locations
            .get(short)
            .filter(|loc| loc.offset_key == session_id && loc.path.exists())
        {
            return loc.path.clone();
        }
        transcript::newest_transcript_for_session(&self.cfg.projects_root, session_id)
            .unwrap_or_else(|| {
                transcript::transcript_path(&self.cfg.projects_root, cwd, session_id)
            })
    }

    fn auth_recovery_quiescent(&self, short: &str) -> bool {
        let Some(status) = self.last_status.get(short) else { return true };
        if status.tempo.as_deref().is_none_or(|tempo| matches!(tempo, "idle" | "blocked")) {
            return true;
        }
        let on_disk = super::StateJson::read(&self.cfg.jobs_root, short);
        silent_since_native_respawn(status, on_disk.as_ref())
    }

    /// Prepare a reply for delivery off the loop. The turn id and the
    /// fingerprint are recorded first, so the transcript tail cannot observe
    /// the injected turn ahead of them.
    pub(super) fn reply_job(
        &self,
        sock: &std::path::Path,
        local_id: &str,
        text: &str,
        ask_picks: Option<Vec<Vec<usize>>>,
        env: std::collections::BTreeMap<String, String>,
        turn_id: Option<uuid::Uuid>,
    ) -> anyhow::Result<ReplyJob> {
        // A hibernated session has left `short_by_session`, so derive the short
        // from the session id. That resolves on any machine, so without a trace
        // of the session on disk a misrouted reply would cold-resume a duplicate
        // worker for another daemon's session. Claude Code keeps no job folder
        // for a session it served from a spare; the conversation is there.
        let short = if let Ok(short) = self.resolve_short(local_id) {
            short
        } else {
            let short = self.resolve_short_for_removal(local_id)?;
            let here = self.cfg.jobs_root.join(&short).is_dir()
                || transcript::launch_cwd(&self.cfg.projects_root, local_id).is_some()
                || super::first_context::waits(&short);
            if !here {
                return Err(NotHere(local_id.to_owned()).into());
            }
            short
        };
        let first = ask_picks.is_none().then(|| super::first_context::take(&short, text)).flatten();
        let typed = first.as_ref().map(|first| first.before(text));
        let typed = typed.as_deref().unwrap_or(text);
        self.note_turn(local_id, typed, turn_id);
        self.note_delivered(local_id, typed);
        let words_at = typed.len() - text.len();
        let job = self.reply_job_for(sock, &short, local_id, typed, ask_picks, env);
        Ok(ReplyJob { words_at, first, ..job })
    }

    pub(super) fn reply_job_for(
        &self,
        sock: &std::path::Path,
        short: &str,
        local_id: &str,
        text: &str,
        ask_picks: Option<Vec<Vec<usize>>>,
        env: std::collections::BTreeMap<String, String>,
    ) -> ReplyJob {
        ReplyJob {
            sock: sock.to_path_buf(),
            short: short.to_owned(),
            local_id: local_id.to_owned(),
            text: text.to_owned(),
            ask_picks,
            env,
            busy: self.is_busy(short),
            started: self.last_status.get(short).and_then(|s| s.started_at),
            past_line: past_line::holds_for(
                self.last_status.get(short).and_then(|s| s.version.as_deref()),
            ),
            pinned_transcript: self.transcript_locations.get(short).map(|loc| loc.path.clone()),
            pending_asks: self.pending_asks.clone(),
            form_open: self.last_status.get(short).is_some_and(|s| s.asking),
            // The roster calls a worker at the folder-trust dialog active.
            blocked: self.attach.snapshot(short).is_some_and(|a| a.trust_prompt)
                || self
                    .last_status
                    .get(short)
                    .is_some_and(|s| s.tempo.as_deref() == Some("blocked")),
            voice: std::sync::Arc::clone(&self.voice),
            launcher: self.launcher(),
            first: None,
            words_at: 0,
            patience: None,
        }
    }

    pub(super) async fn deliver_reply(
        &self,
        sock: &std::path::Path,
        local_id: &str,
        text: &str,
        ask_picks: Option<Vec<Vec<usize>>>,
        env: &std::collections::BTreeMap<String, String>,
        turn_id: Option<uuid::Uuid>,
    ) -> anyhow::Result<()> {
        let job = self.reply_job(sock, local_id, text, ask_picks, env.clone(), turn_id)?;
        Box::pin(job.deliver()).await
    }

    /// Whether the worker's last status reported a non-idle tempo (mid-turn).
    pub(super) fn is_busy(&self, short: &str) -> bool {
        self.last_status
            .get(short)
            .and_then(|s| s.tempo.as_deref())
            .is_some_and(|tempo| tempo != "idle")
    }
}

/// An open question form, to be answered past a message that waits.
pub(super) struct OpenForm {
    sock: std::path::PathBuf,
    short: String,
    local_id: String,
    events: tokio::sync::mpsc::Sender<AdapterEvent>,
    pending_asks: super::super::PendingAsks,
    asked: Option<serde_json::Value>,
    /// The keys that pick the options; without them the form is closed.
    keys: Option<Vec<Vec<u8>>>,
    /// Closing it is the whole answer.
    keeps_planning: bool,
}

impl OpenForm {
    pub(super) const fn picked(&self) -> bool {
        self.keys.is_some() || self.keeps_planning
    }

    /// `false`: a pick of a question that was gone, still to be said in words.
    pub(super) async fn answer(self) -> anyhow::Result<bool> {
        let up = dialog(&self.sock, &self.short, self.asked.as_ref()).await;
        let done = match (up, &self.keys) {
            (Dialog::Up, Some(keys)) => {
                socket::attach_answer_keys(&self.sock, &self.short, keys).await
            }
            (Dialog::Up, None) => socket::attach_interrupt(&self.sock, &self.short).await,
            (Dialog::Gone, _) => Ok(()),
            (Dialog::Unseen, _) => Err(NotSeen.into()),
        };
        if let Err(err) = done {
            // Still open: the next try finds it again.
            if let Ok(mut asks) = self.pending_asks.lock() {
                asks.entry(self.local_id).or_insert(self.asked);
            }
            return Err(err);
        }
        let plan = self.asked.as_ref().is_some_and(is_plan);
        if up == Dialog::Gone && plan && self.picked() {
            let _ = self.events.send(answered_already(&self.local_id)).await;
        }
        let said = up == Dialog::Up || plan || !self.picked();
        let local_id = self.local_id;
        let _ = self.events.send(AdapterEvent::AskResolved { local_id: local_id.clone() }).await;
        let _ = self.events.send(AdapterEvent::PlanResolved { local_id }).await;
        Ok(said)
    }
}

impl Driver {
    /// The form `local_id` has open: `asked` from its hook, else what the roster last showed.
    #[allow(clippy::option_option)]
    pub(super) fn open_form(
        &self,
        local_id: &str,
        asked: Option<Option<serde_json::Value>>,
        picks: Option<&[Vec<usize>]>,
    ) -> Option<OpenForm> {
        let short = self.resolve_short(local_id).ok()?;
        if asked.is_none() && !self.last_status.get(&short).is_some_and(|s| s.asking) {
            return None;
        }
        let asked = asked.flatten();
        let keeps_planning = keeps_planning(asked.as_ref(), picks);
        let keys = asked
            .as_ref()
            .zip(picks)
            .filter(|_| !keeps_planning)
            .and_then(|(asked, picks)| ask_keystrokes(asked, picks));
        Some(OpenForm {
            sock: self.cfg.discovery.locate()?,
            short,
            local_id: local_id.to_owned(),
            events: self.events.clone(),
            pending_asks: self.pending_asks.clone(),
            asked,
            keys,
            keeps_planning,
        })
    }
}

/// One reply on its way into a worker. The loop-owned state it needs is
/// read when the job is built: the session's lane keeps every other command
/// for it waiting until the job is done.
#[allow(clippy::struct_excessive_bools)]
pub(super) struct ReplyJob {
    sock: std::path::PathBuf,
    short: String,
    local_id: String,
    text: String,
    /// Where the message itself begins in `text`, behind the context it carries.
    words_at: usize,
    first: Option<super::first_context::FirstContext>,
    ask_picks: Option<Vec<Vec<usize>>>,
    env: std::collections::BTreeMap<String, String>,
    busy: bool,
    /// When the worker started, as the last roster poll said.
    started: Option<i64>,
    /// See [`past_line`].
    past_line: bool,
    pinned_transcript: Option<std::path::PathBuf>,
    pending_asks: super::super::PendingAsks,
    /// The last roster poll showed a question form no hook reported.
    form_open: bool,
    /// The last roster poll showed the worker waiting for somebody.
    blocked: bool,
    voice: std::sync::Arc<super::voice::VoiceClocks>,
    launcher: super::spawn::Launcher,
    /// Without it a message that is not taken at once is let go.
    pub(super) patience: Option<super::lanes::Patience>,
}

impl ReplyJob {
    pub(super) fn local_id(&self) -> &str {
        &self.local_id
    }

    /// Without a look at the screen.
    #[cfg(test)]
    pub(super) const fn type_at_once(&mut self) {
        self.busy = true;
    }

    /// What a message is, it says at its beginning.
    pub(super) fn words(&self) -> &str {
        &self.text[self.words_at..]
    }

    pub(super) async fn report_lost(&self, turn: &super::PeerTurn, err: &anyhow::Error) {
        let payload = super::peer_queue::lost_payload(turn, &err.to_string());
        let lost = crate::adapters::message(&self.local_id, payload);
        let _ = self.launcher.events.send(lost).await;
    }

    /// A sender whose page is closed, or a program, never hears of the command's failure.
    pub(super) async fn say_undelivered(&self, err: &anyhow::Error) {
        if err.is::<NotBack>() {
            self.say_in_timeline(NOT_BACK_TEXT).await;
        } else if err.is::<WorkerDown>() {
            self.say_in_timeline(NOT_STARTED_TEXT).await;
        }
    }

    async fn resolved(&self) {
        let local_id = self.local_id.clone();
        let events = &self.launcher.events;
        let _ = events.send(AdapterEvent::AskResolved { local_id: local_id.clone() }).await;
        let _ = events.send(AdapterEvent::PlanResolved { local_id }).await;
    }

    async fn chose(&self, mode: PermissionMode) {
        let fields = StatusFields { chosen_mode: Some(mode), ..StatusFields::default() };
        let _ = self.launcher.events.send(fields.event(self.local_id.clone())).await;
    }

    /// Deliver a user message to a worker, handling a pending `AskUserQuestion`
    /// form. With structured `ask_picks` and the hook-captured questions we
    /// answer the form *natively* — keystrokes on the real form, so claude
    /// records a genuine `tool_result` with the selected labels.
    /// Otherwise (free-text answer, missing questions, keystroke failure) fall
    /// back to dismiss-then-reply: attach+ESC the form away, then `reply` the
    /// text (claude records the ask as declined and reads the text as a new
    /// user turn). A form no hook reported is always dismissed that way.
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn deliver(&self) -> anyhow::Result<()> {
        let (sock, short, local_id) = (self.sock.as_path(), self.short.as_str(), &self.local_id);
        // A reply to an exited worker is ENOJOB'd and lost: revive it first.
        self.launcher
            .resume_if_hibernated(sock, short, local_id, &self.env)
            .await
            .map_err(WorkerDown)?;
        // A bare `reply` into an open AskUserQuestion form presses Enter on the
        // highlighted option and swallows the text.
        let peer = crate::adapters::is_peer_envelope(self.words());
        let pending_ask = match self.pending_asks.lock() {
            Ok(m) if peer && m.contains_key(local_id) => return Err(AskOpened.into()),
            Ok(mut m) => m.remove(local_id),
            Err(_) => None,
        };
        let hookless_form =
            pending_ask.is_none() && self.form_open && still_asking(sock, short).await;
        if peer && hookless_form {
            return Err(AskOpened.into());
        }
        let pending_ask = pending_ask.or_else(|| hookless_form.then_some(None));
        let mut had_pending_ask = pending_ask.is_some();
        if let Some(questions) = pending_ask {
            let up = dialog(sock, short, questions.as_ref()).await;
            let plan = questions.as_ref().is_some_and(is_plan);
            let keep = keeps_planning(questions.as_ref(), self.ask_picks.as_deref());
            if !hookless_form && up == Dialog::Unseen {
                if let Ok(mut asks) = self.pending_asks.lock() {
                    asks.entry(local_id.clone()).or_insert(questions);
                }
                return Err(NotSeen.into());
            }
            if plan && self.ask_picks.is_some() && (keep || up == Dialog::Gone) {
                if up == Dialog::Gone {
                    let _ = self.launcher.events.send(answered_already(local_id)).await;
                } else if let Err(err) = socket::attach_interrupt(sock, short).await {
                    if let Ok(mut asks) = self.pending_asks.lock() {
                        asks.entry(local_id.clone()).or_insert(questions);
                    }
                    return Err(err);
                }
                self.resolved().await;
                return Ok(());
            }
            let native_picks = self
                .ask_picks
                .as_ref()
                .and_then(|picks| questions.as_ref().and_then(|q| ask_keystrokes(q, picks)));
            if up != Dialog::Up {
                tracing::info!(%short, ?up, "the form was gone before its answer; delivering the text");
                had_pending_ask = false;
            } else if let Some(chunks) = native_picks {
                let accepts_plan = questions.as_ref() == Some(&super::super::plan_form_questions())
                    && self.ask_picks.as_deref() == Some(&[vec![0]]);
                let plan_mode = if accepts_plan {
                    let screen = socket::menu_on_screen(sock, short).await;
                    Some(super::settings::plan_mode_on_screen(screen.as_deref()))
                } else {
                    None
                };
                match socket::attach_answer_keys(sock, short, &chunks).await {
                    Ok(()) => {
                        tracing::info!(%short, ?plan_mode, "answered ask form natively via keystrokes");
                        if let Some(mode) = plan_mode {
                            let key = self.launcher.machine_key.as_deref();
                            super::settings::choose_mode(short, mode, key);
                            // Edits alone have no name of their own on the server.
                            if mode == PermissionMode::Auto.claude_flag() {
                                self.chose(PermissionMode::Auto).await;
                            }
                        }
                        // PostToolUse emits `resolved` too; this one drops the
                        // live card at once (idempotent client-side).
                        self.resolved().await;
                        return Ok(());
                    }
                    Err(err) => {
                        // No ESC fallback: the pending-ask record can be stale,
                        // and an ESC would then abort whatever runs on screen.
                        // A stray text reply is harmless by comparison.
                        tracing::warn!(%err, %short, "native ask answer failed; delivering text reply without ESC");
                    }
                }
            } else if self.ask_picks.is_none() || hookless_form {
                // A free-text answer: the form must go before the text lands,
                // or claude records option 1 and swallows the text.
                if let Err(err) = socket::attach_interrupt(sock, short).await {
                    tracing::warn!(%err, %short, "failed to dismiss pending ask form");
                } else {
                    tracing::info!(%short, "dismissed pending ask form before free-text reply");
                    // PostToolUse never fires for a cancelled ask.
                    self.resolved().await;
                    // Give the TUI a beat to settle after the ESC.
                    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                }
            }
            // The user has answered either way: drop the live card.
            self.resolved().await;
        }
        Box::pin(self.submit_text(had_pending_ask)).await?;
        if let Some(first) = &self.first {
            first.sent();
        }
        Ok(())
    }

    /// Type the text into the worker's composer and see it submitted. Fails
    /// with [`socket::QuestionOpen`] when a menu is in the way.
    #[allow(clippy::cognitive_complexity)]
    async fn submit_text(&self, had_pending_ask: bool) -> anyhow::Result<()> {
        let (sock, short, local_id, text) =
            (self.sock.as_path(), self.short.as_str(), self.local_id.as_str(), self.text.as_str());
        let spoken = cctui_proto::injected::is_spoken_prompt(self.words());
        let hop = |name: &str| {
            if spoken {
                self.voice.hop(local_id, name);
            }
        };
        let epoch = socket::keys_epoch(short);
        // The `reply` op types into the live composer, which is not empty after
        // an ESC ESC draft restore. Only an idle worker with no form up is safe
        // to clear (mid-turn the composer is a queue, and a form eats the keys).
        // The clear is skipped when a look at the screen finds the composer empty.
        // The first whole picture is enough for that where the last reply of ours
        // left it empty; a worker just started, or one whose last delivery failed,
        // is looked at until its screen is quiet.
        let at_once = socket::take_known_empty(short, self.started);
        let may_clear = !had_pending_ask && !self.busy;
        if may_clear {
            let outcome = self.empty_composer(at_once).await?;
            hop(match outcome {
                socket::ComposerClear::SeenAtOnce => "composer empty at once",
                socket::ComposerClear::Skipped => "composer empty on screen",
                socket::ComposerClear::Cleared => "composer cleared",
                socket::ComposerClear::Kept => "composer left as it is",
            });
        }
        // Typed into an open prompt, the text would choose an option.
        if self.blocked && !had_pending_ask && socket::menu_is_open(sock, short).await {
            self.wait_for_answer().await?;
        }
        let watch = self.past_line.then(|| past_line::Watch::begin(self)).flatten();
        let (confirm, sent_at) = self.reply_once_it_runs().await?;
        hop("reply op acked");
        // An Enter would send what somebody has begun to write there.
        if self.past_line {
            if let Some(watch) = watch {
                tokio::spawn(watch.compare());
            }
            socket::note_composer_emptied(short, epoch, self.started);
            return Ok(());
        }
        let submitted = if text.contains('\n') {
            if spoken && self.prompt_taken(&confirm, sent_at).await {
                hop("submitted without an Enter");
                true
            } else if let Err(err) =
                Box::pin(socket::attach_submit(sock, short, text, &confirm)).await
            {
                tracing::warn!(%err, %short, "failed to submit multiline reply draft");
                Box::pin(self.see_it_taken(&confirm, err)).await?
            } else {
                hop("draft submitted");
                true
            }
        } else {
            true
        };
        if submitted {
            socket::note_composer_emptied(short, epoch, self.started);
        }
        Ok(())
    }

    /// Leave nothing in the composer that the text could be glued to, if it could, and wait out a
    /// menu.
    async fn empty_composer(&self, at_once: bool) -> anyhow::Result<socket::ComposerClear> {
        let (sock, short) = (self.sock.as_path(), self.short.as_str());
        let keep = self.past_line;
        let looked = std::time::Instant::now();
        let mut clear =
            socket::attach_clear_composer_unless_empty(sock, short, at_once, keep).await;
        let ms = u64::try_from(looked.elapsed().as_millis()).unwrap_or(u64::MAX);
        let way = clear.as_ref().map_or("question_or_error", |clear| clear.as_str());
        tracing::info!(%short, way, ms, "look at the composer before a message");
        if matches!(&clear, Err(err) if err.is::<socket::QuestionOpen>()) {
            self.wait_for_answer().await?;
            clear = socket::attach_clear_composer_unless_empty(sock, short, false, keep).await;
        }
        let clear = match clear {
            Err(err) if err.is::<socket::QuestionOpen>() => return Err(err),
            clear => clear,
        };
        let outcome = clear.unwrap_or_else(|err| {
            tracing::warn!(%err, %short, "failed to clear composer before reply");
            socket::ComposerClear::Cleared
        });
        tracing::debug!(%short, composer_clear = outcome.as_str(), "pre-reply clear");
        Ok(outcome)
    }

    /// The `reply` op, tried again while the worker is starting. Returns what a submit is
    /// confirmed by and when the text went out.
    async fn reply_once_it_runs(&self) -> anyhow::Result<(socket::SubmitConfirm, i64)> {
        const AGAIN: std::time::Duration =
            std::time::Duration::from_millis(if cfg!(test) { 20 } else { 500 });
        let (sock, short) = (self.sock.as_path(), self.short.as_str());
        let request = json!({"proto":1,"op":"reply","short":short,"text":self.text});
        let since = tokio::time::Instant::now();
        let mut waited = false;
        loop {
            // Baseline before the reply op: a build that auto-submits multiline
            // replies grows the transcript immediately, and a later baseline would
            // hide that submit from the confirm loop. A worker that came back wrote
            // lines of its own, and is no longer in the middle of a turn.
            let confirm = self.submit_confirm(self.busy && !waited);
            let sent_at = chrono::Utc::now().timestamp_millis();
            match socket::call::<serde_json::Value>(sock, &request).await {
                Err(err) if is_restarting(&err) => {}
                sent => {
                    if waited {
                        self.patience.iter().for_each(super::lanes::Patience::end);
                        let ms = u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX);
                        tracing::info!(%short, ms, ok = sent.is_ok(), "message waited for a restart");
                    }
                    let resp = sent?;
                    tracing::debug!(?resp, %short, "reply ack");
                    return Ok((confirm, sent_at));
                }
            }
            if !waited && let Some(patience) = &self.patience {
                self.begin_waiting(patience).await;
            }
            waited = true;
            if since.elapsed() >= COMES_BACK {
                self.patience.iter().for_each(super::lanes::Patience::end);
                return Err(NotBack.into());
            }
            let stopped = async {
                match &self.patience {
                    Some(patience) => patience.stop.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = stopped => return Err(super::lanes::CalledOff { untyped: true }.into()),
                () = tokio::time::sleep(AGAIN) => {}
            }
            // Claude Code may give the restart up: then the worker is started from here.
            self.launcher
                .resume_if_hibernated(sock, short, &self.local_id, &self.env)
                .await
                .map_err(WorkerDown)?;
            // The new worker may stand in a dialog, or have a draft restored.
            self.empty_composer(false).await?;
            if let Some(patience) = &self.patience {
                patience.begin();
            }
        }
    }

    /// Wait for a message that `failed` to submit: no confirmation while it stands in the input
    /// line, and no failure either, since a sender told of one sends it again and it would stand
    /// there twice. `false` when nothing shows where it is.
    async fn see_it_taken(
        &self,
        confirm: &socket::SubmitConfirm,
        failed: anyhow::Error,
    ) -> anyhow::Result<bool> {
        let question = failed.downcast_ref::<socket::QuestionOpen>();
        let Some(patience) = &self.patience else {
            return if question.is_some() { Err(failed) } else { Ok(false) };
        };
        self.begin_waiting(patience).await;
        let since = tokio::time::Instant::now();
        let message = socket::Standing {
            text: &self.text,
            confirm,
            pressed: question != Some(&socket::QuestionOpen::BeforeEnter),
            edited: failed.is::<socket::HandEdited>(),
            stop: &patience.stop,
            slow_after: STANDS_LONG,
        };
        let say = |menu| self.say_in_timeline(if menu { QUESTION_TEXT } else { STANDS_LONG_TEXT });
        let wait = socket::attach_submit_patiently(&self.sock, &self.short, &message, say);
        let stood = Box::pin(wait).await;
        patience.end();
        match stood {
            socket::Stood::Taken => {
                tracing::info!(short = %self.short, "a message that stood in the input line was taken");
                Ok(true)
            }
            socket::Stood::Unclear => Ok(false),
            socket::Stood::OutOfSight => {
                self.say_in_timeline(OUT_OF_SIGHT_TEXT).await;
                Ok(false)
            }
            socket::Stood::Lost if patience.stop.is_cancelled() => {
                Err(super::lanes::CalledOff { untyped: false }.into())
            }
            socket::Stood::Lost => {
                // The page and the terminal app stopped listening for the result long ago.
                if since.elapsed() >= STANDS_LONG {
                    self.say_in_timeline(ENDED_TEXT).await;
                }
                Err(NotTaken.into())
            }
        }
    }

    async fn begin_waiting(&self, patience: &super::lanes::Patience) {
        patience.begin();
        if let Some(held) = patience.held() {
            let _ = self.launcher.events.send(held).await;
        }
    }

    /// Nothing is typed while a question or a permission prompt is open: wait until somebody has
    /// answered it.
    async fn wait_for_answer(&self) -> anyhow::Result<()> {
        const LOOK: std::time::Duration =
            std::time::Duration::from_millis(if cfg!(test) { 100 } else { 3000 });
        let Some(patience) = &self.patience else {
            return Err(socket::QuestionOpen::BeforeTyping.into());
        };
        self.begin_waiting(patience).await;
        let since = tokio::time::Instant::now();
        let mut said = false;
        while !socket::menu_is_over(&self.sock, &self.short).await {
            if !said && since.elapsed() >= STANDS_LONG {
                said = true;
                self.say_in_timeline(QUESTION_TEXT).await;
            }
            tokio::select! {
                () = patience.stop.cancelled() => return Err(super::lanes::CalledOff { untyped: true }.into()),
                () = tokio::time::sleep(LOOK) => {}
            }
        }
        patience.end();
        Ok(())
    }

    async fn say_in_timeline(&self, text: &str) {
        let said = notice(&self.local_id, text);
        let _ = self.launcher.events.send(said).await;
    }

    /// Whether an idle worker took a reply sent at `sent_at` (epoch ms) on its
    /// own: its user line, the answer starting, or the worker persisting a
    /// working tempo since. Pressing Enter into a worker already answering
    /// waits out its spinner and can submit an empty line.
    async fn prompt_taken(&self, confirm: &socket::SubmitConfirm, sent_at: i64) -> bool {
        if matches!(confirm, socket::SubmitConfirm::Composer) {
            return false;
        }
        let deadline = tokio::time::Instant::now() + TAKEN_WAIT;
        loop {
            if socket::turn_entry_landed(confirm)
                || working_since(
                    super::StateJson::read(&self.launcher.jobs_root, &self.short).as_ref(),
                    sent_at,
                )
            {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(TAKEN_POLL).await;
        }
    }

    /// Pick the submit-confirmation signal for a worker: transcript growth
    /// when idle (the only signal image ingestion can't fake), the composer
    /// emptying when mid-turn (a submit only queues the message, so the
    /// transcript won't grow and the spinner repaints either way), repaint when
    /// no transcript can be located.
    fn submit_confirm(&self, busy: bool) -> socket::SubmitConfirm {
        if busy {
            return socket::SubmitConfirm::Composer;
        }
        let path = self.pinned_transcript.clone().or_else(|| {
            transcript::newest_transcript_for_session(&self.launcher.projects_root, &self.local_id)
        });
        path.map_or(socket::SubmitConfirm::Repaint, |path| {
            let baseline = std::fs::metadata(&path).map_or(0, |m| m.len());
            socket::SubmitConfirm::Transcript { path, baseline }
        })
    }
}

/// Read a bounded tail, ignoring metadata but refusing to restart after a new
/// user message, a tool call, or a successful assistant response.
fn tail_has_gateway_auth_error(path: &std::path::Path) -> anyhow::Result<bool> {
    let (bytes, _) = transcript::read_tail(path, 256 * 1024)?;
    Ok(gateway_auth_at_tail(&String::from_utf8_lossy(&bytes)))
}

fn gateway_auth_at_tail(tail: &str) -> bool {
    for line in tail.lines().rev() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        match value["type"].as_str() {
            Some("user") => return false,
            Some("assistant") => {
                let content = &value["message"]["content"];
                if let Some(text) = content.as_str() {
                    return cctui_proto::adapter::is_gateway_auth_error(text);
                }
                let Some(blocks) = content.as_array() else { return false };
                return blocks.len() == 1
                    && blocks[0]["type"] == "text"
                    && blocks[0]["text"]
                        .as_str()
                        .is_some_and(cctui_proto::adapter::is_gateway_auth_error);
            }
            _ => {}
        }
    }
    false
}

/// A worker the native supervisor revived keeps the `active` tempo it was
/// respawned with until the worker itself reports again. When the worker has
/// persisted nothing since that respawn and its last durable tempo is idle, the
/// live `active` is the supervisor's stale seed, not a turn in flight. Live
/// workers rewrite `state.json` as soon as they start a turn, so any write after
/// the respawn keeps the busy guard in force.
fn silent_since_native_respawn(
    status: &super::StatusSnapshot,
    on_disk: Option<&super::StateJson>,
) -> bool {
    let (Some("respawn"), Some(started_at), Some(on_disk)) =
        (status.source.as_deref(), status.started_at, on_disk)
    else {
        return false;
    };
    if on_disk.tempo.as_deref() != Some("idle") {
        return false;
    }
    on_disk
        .updated_at
        .as_deref()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .is_some_and(|at| at.timestamp_millis() <= started_at)
}

fn working_since(state: Option<&super::StateJson>, since_ms: i64) -> bool {
    let Some(state) = state else { return false };
    state.tempo.as_deref().is_some_and(|tempo| tempo != "idle")
        && state
            .updated_at
            .as_deref()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| at.timestamp_millis() >= since_ms)
}

/// A refusal that leaves the worker as it is and lets the reply through.
#[derive(Debug, thiserror::Error)]
#[error("auth recovery refused: {0}")]
struct RecoveryDeferred(&'static str);

/// The gateway token the worker was launched with, from its managed settings.
fn held_gateway_token(short: &str) -> Option<String> {
    let path = super::settings::hook_settings_path(&format!("hook-settings-{short}.json"))?;
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    value["env"]["ANTHROPIC_AUTH_TOKEN"].as_str().map(str::to_owned)
}

/// The working directory a transcript records on its first line that has one.
fn transcript_cwd(path: &std::path::Path) -> Option<String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(path).ok()?;
    std::io::BufReader::new(file).lines().map_while(Result::ok).take(200).find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(&line).ok()?;
        value["cwd"].as_str().filter(|cwd| !cwd.is_empty()).map(str::to_owned)
    })
}

fn valid_recovery_env(env: &std::collections::BTreeMap<String, String>) -> bool {
    env.get("ANTHROPIC_AUTH_TOKEN").is_some_and(|t| t.starts_with("cctui_s_"))
        && env.get("ANTHROPIC_BASE_URL").is_some_and(|url| !url.trim().is_empty())
}

/// Whether the pick is "No, keep planning". That row of claude's dialog is a text field by now,
/// where claude would wait and hold every later message, so the dialog is closed instead.
fn keeps_planning(questions: Option<&serde_json::Value>, picks: Option<&[Vec<usize>]>) -> bool {
    picks == Some(&[vec![super::super::PLAN_KEEP_PLANNING]]) && questions.is_some_and(is_plan)
}

/// Translate a structured ask answer into the keystroke chunks that drive the
/// real `AskUserQuestion` form. `questions` is the raw
/// `tool_input.questions` array captured by the ask-hook; `picks` is one list
/// of 0-based option indices per question, in question order.
///
/// Form grammar (verified live against claude 2.1.162):
///   - single-select: the option digit (`1`-`9`) selects and auto-advances
///   - multiSelect: digits toggle options; `Tab` advances to the next question
///   - every form except a lone single-select question ends on a "Review your
///     answers" screen whose option 1 is "Submit answers" → final `1` submits
///
/// Returns `None` when the answer can't be expressed as form keystrokes
/// (count mismatch, out-of-range/duplicate picks, empty pick on a question,
/// several picks on a single-select) — the caller then falls back to the
/// dismiss-then-reply path, which handles free-text answers too.
pub(super) fn ask_keystrokes(
    questions: &serde_json::Value,
    picks: &[Vec<usize>],
) -> Option<Vec<Vec<u8>>> {
    let qs = questions.as_array()?;
    if qs.is_empty() || qs.len() != picks.len() {
        return None;
    }
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut any_multi = false;
    for (q, p) in qs.iter().zip(picks) {
        let n_opts = q.get("options").and_then(serde_json::Value::as_array)?.len();
        // Digits only address rows 1-9; real forms have ≤4 options, so >9 means
        // we're misreading the payload — bail to the fallback.
        if n_opts == 0 || n_opts > 9 || p.is_empty() || p.iter().any(|&i| i >= n_opts) {
            return None;
        }
        if q.get("multiSelect").and_then(serde_json::Value::as_bool).unwrap_or(false) {
            any_multi = true;
            let mut sorted = p.clone();
            sorted.sort_unstable();
            sorted.dedup();
            if sorted.len() != p.len() {
                return None; // duplicate picks — toggling twice would deselect
            }
            for &i in &sorted {
                chunks.push(vec![b'1' + u8::try_from(i).ok()?]);
            }
            chunks.push(vec![b'\t']); // advance to the next question / review
        } else {
            if p.len() != 1 {
                return None;
            }
            chunks.push(vec![b'1' + u8::try_from(p[0]).ok()?]);
        }
    }
    // The review screen ("1. Submit answers") shows for every form except a
    // lone single-select question, which submits straight from its digit.
    if qs.len() > 1 || any_multi {
        chunks.push(vec![b'1']);
    }
    Some(chunks)
}

/// A peer turn reached the reply path while an ask form was up: it was not
/// delivered, and the form was left alone.
#[derive(Debug, thiserror::Error)]
#[error("an ask form is open; the peer turn waits for it")]
pub(super) struct AskOpened;

/// What became of a message, for the conversation.
pub(super) fn notice(local_id: &str, text: &str) -> AdapterEvent {
    let payload = json!({
        "role": "system_marker",
        "marker": "cctui/message-stands",
        "text": text,
        "notice": true,
        "at": chrono::Utc::now().timestamp_millis(),
    });
    AdapterEvent::Message { local_id: local_id.to_owned(), payload, turn_id: None }
}

fn answered_already(local_id: &str) -> AdapterEvent {
    notice(local_id, "The plan was already answered in the terminal, so nothing was sent.")
}

/// Neither a job folder nor a conversation of the session is on this machine.
#[derive(Debug, thiserror::Error)]
#[error("session {0} is not on this machine")]
pub(super) struct NotHere(String);

/// The worker could not be started, so nothing was typed: trying again later
/// cannot deliver the text twice.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(super) struct WorkerDown(anyhow::Error);

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_session_without_a_job_folder_is_known_by_its_conversation() {
        let (d, _events) = super::super::test_support::driver();
        let sock = std::path::Path::new("/run/none.sock");
        let id = "deadbeef-0000-4000-8000-00000000000a";
        let job = || d.reply_job(sock, id, "hello", None, std::collections::BTreeMap::new(), None);
        let refused = job().err().expect("no trace of it here");
        assert!(refused.is::<NotHere>(), "{refused}");
        let filed = d.cfg.projects_root.join("-work-a");
        std::fs::create_dir_all(&filed).unwrap();
        std::fs::write(filed.join(format!("{id}.jsonl")), "{\"cwd\":\"/work/a\"}\n").unwrap();
        assert!(job().is_ok(), "its conversation is here");
    }

    #[test]
    fn ask_keystrokes_single_question_single_select() {
        // One single-select question: the digit submits directly, no review.
        let qs =
            json!([{ "question": "Red or blue?", "options": [{"label":"Red"},{"label":"Blue"}] }]);
        assert_eq!(ask_keystrokes(&qs, &[vec![1]]), Some(vec![b"2".to_vec()]));
    }

    #[test]
    fn only_the_third_row_of_a_plan_keeps_planning() {
        let plan = super::super::super::plan_form_questions();
        assert!(keeps_planning(Some(&plan), Some(&[vec![2]])));
        assert!(!keeps_planning(Some(&plan), Some(&[vec![1]])));
        assert!(!keeps_planning(Some(&plan), None));
        let ask =
            json!([{ "question": "?", "options": [{"label":"A"},{"label":"B"},{"label":"C"}] }]);
        assert!(!keeps_planning(Some(&ask), Some(&[vec![2]])));
    }

    #[test]
    fn ask_keystrokes_multiselect_tabs_then_submits() {
        // One multiSelect question: toggle digits, Tab to review, 1 submits.
        let qs = json!([{ "question": "Which?", "multiSelect": true,
            "options": [{"label":"A"},{"label":"B"},{"label":"C"}] }]);
        assert_eq!(
            ask_keystrokes(&qs, &[vec![2, 0]]), // unsorted on purpose
            Some(vec![b"1".to_vec(), b"3".to_vec(), b"\t".to_vec(), b"1".to_vec()])
        );
    }

    #[test]
    fn ask_keystrokes_multi_question_ends_on_review() {
        // multiSelect then single-select: toggles+Tab, digit, then review `1`.
        let qs = json!([
            { "question": "Fruits?", "multiSelect": true,
              "options": [{"label":"Apple"},{"label":"Banana"},{"label":"Cherry"}] },
            { "question": "Drink?", "options": [{"label":"Tea"},{"label":"Coffee"}] },
        ]);
        assert_eq!(
            ask_keystrokes(&qs, &[vec![0, 2], vec![1]]),
            Some(vec![b"1".to_vec(), b"3".to_vec(), b"\t".to_vec(), b"2".to_vec(), b"1".to_vec()])
        );
    }

    #[test]
    fn ask_keystrokes_rejects_unanswerable_shapes() {
        let qs = json!([{ "question": "Q", "options": [{"label":"A"},{"label":"B"}] }]);
        // count mismatch / empty pick / out of range / multi-pick on single-select
        assert_eq!(ask_keystrokes(&qs, &[]), None);
        assert_eq!(ask_keystrokes(&qs, &[vec![]]), None);
        assert_eq!(ask_keystrokes(&qs, &[vec![2]]), None);
        assert_eq!(ask_keystrokes(&qs, &[vec![0, 1]]), None);
        // duplicate toggles on multiSelect would cancel out
        let mq = json!([{ "question": "Q", "multiSelect": true,
            "options": [{"label":"A"},{"label":"B"}] }]);
        assert_eq!(ask_keystrokes(&mq, &[vec![0, 0]]), None);
        // not an array at all
        assert_eq!(ask_keystrokes(&json!({}), &[vec![0]]), None);
    }
}

#[cfg(test)]
mod auth_recovery_tests {
    use super::*;

    #[test]
    fn auth_recovery_stops_at_real_progress_or_user_input() {
        let failure = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Please run /login · API Error: 401 Invalid bearer token"}]}}"#;
        assert!(gateway_auth_at_tail(failure));
        assert!(gateway_auth_at_tail(&format!("{failure}\n{{\"type\":\"system\"}}")));
        for next in [
            r#"{"type":"user","message":{"content":"retry"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use"}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done"}]}}"#,
        ] {
            assert!(!gateway_auth_at_tail(&format!("{failure}\n{next}")));
        }
    }

    #[tokio::test]
    async fn recovery_refuses_a_busy_worker_before_touching_the_socket() {
        let (mut driver, _events) = super::super::test_support::driver();
        let short = "aabbccdd";
        let status = super::super::StatusSnapshot {
            tempo: Some("active".into()),
            state: None,
            detail: None,
            name: None,
            activity: None,
            model: None,
            effort: None,
            source: None,
            version: None,
            started_at: None,
            asking: false,
        };
        driver.last_status.insert(short.into(), status);
        let error = driver
            .recover_gateway_auth(
                std::path::Path::new("/nonexistent/socket"),
                "aabbccdd-0000-0000-0000-000000000000",
                &std::collections::BTreeMap::new(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("worker is busy"));
    }

    #[tokio::test]
    async fn recovery_refuses_missing_gateway_credentials_without_killing() {
        let (driver, _events) = super::super::test_support::driver();
        let short = "aabbccdd";
        let session = "aabbccdd-0000-0000-0000-000000000000";
        let job = driver.cfg.jobs_root.join(short);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            serde_json::json!({"sessionId":session,"cwd":"/project"}).to_string(),
        )
        .unwrap();
        let transcript =
            transcript::transcript_path(&driver.cfg.projects_root, "/project", session);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(transcript, r#"{"type":"assistant","message":{"content":[{"type":"text","text":"API Error: 401 Invalid bearer token"}]}}"#).unwrap();
        let error = driver
            .recover_gateway_auth(
                std::path::Path::new("/nonexistent/socket"),
                session,
                &std::collections::BTreeMap::new(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no complete gateway credential"), "{error}");
        assert!(job.join("state.json").exists());
    }

    const AUTH_FAILURE: &str = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"API Error: 401 Invalid bearer token"}]}}"#;

    #[tokio::test]
    async fn recovery_follows_a_transcript_moved_into_a_worktree() {
        // Production 0.24.5: a session that ran `EnterWorktree` has its
        // transcript only under the worktree's project slug; deriving the path
        // from the launch cwd failed with ENOENT and the session stayed in 401.
        let (driver, _events) = super::super::test_support::driver();
        let short = "aabbccdd";
        let session = "aabbccdd-0000-0000-0000-000000000000";
        let job = driver.cfg.jobs_root.join(short);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId":session,"cwd":"/project"}).to_string(),
        )
        .unwrap();
        let moved = transcript::transcript_path(
            &driver.cfg.projects_root,
            "/project/.claude/worktrees/feature",
            session,
        );
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::write(&moved, AUTH_FAILURE).unwrap();
        assert!(
            !transcript::transcript_path(&driver.cfg.projects_root, "/project", session).exists()
        );
        let error = driver
            .recover_gateway_auth(
                std::path::Path::new("/nonexistent/socket"),
                session,
                &std::collections::BTreeMap::new(),
            )
            .await
            .unwrap_err();
        // Past both transcript checks: only the credential guard remains.
        assert!(error.to_string().contains("no complete gateway credential"), "{error}");
    }

    #[tokio::test]
    async fn recovery_reads_the_pinned_transcript_location_first() {
        let (mut driver, _events) = super::super::test_support::driver();
        let short = "aabbccdd";
        let session = "aabbccdd-0000-0000-0000-000000000000";
        let job = driver.cfg.jobs_root.join(short);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId":session,"cwd":"/project"}).to_string(),
        )
        .unwrap();
        // The pinned file is the live tail and has moved on; a newer stale copy
        // elsewhere still ends on the 401 and must not be trusted.
        let pinned = transcript::transcript_path(&driver.cfg.projects_root, "/pinned", session);
        std::fs::create_dir_all(pinned.parent().unwrap()).unwrap();
        std::fs::write(&pinned, r#"{"type":"user","message":{"content":"retry"}}"#).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&pinned)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let launch = transcript::transcript_path(&driver.cfg.projects_root, "/project", session);
        std::fs::create_dir_all(launch.parent().unwrap()).unwrap();
        std::fs::write(&launch, AUTH_FAILURE).unwrap();
        driver.transcript_locations.insert(
            short.into(),
            super::super::TranscriptLocation {
                path: pinned,
                local_id: session.into(),
                cwd: "/project".into(),
                offset_key: session.into(),
            },
        );
        let error = driver
            .recover_gateway_auth(
                std::path::Path::new("/nonexistent/socket"),
                session,
                &std::collections::BTreeMap::new(),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("transcript has advanced"), "{error}");
    }

    #[tokio::test]
    async fn recovery_restarts_only_the_failed_worker_with_gateway_settings() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let (driver, _events) = super::super::test_support::driver();
        let session = uuid::Uuid::new_v4().to_string();
        let short = session[..8].to_owned();
        let job = driver.cfg.jobs_root.join(&short);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId":session,"cwd":"/project"}).to_string(),
        )
        .unwrap();
        let transcript =
            transcript::transcript_path(&driver.cfg.projects_root, "/project", &session);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(transcript, r#"{"type":"assistant","message":{"content":[{"type":"text","text":"API Error: 401 Invalid bearer token"}]}}"#).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("daemon.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let expected_short = short.clone();
        let expected_session = session.clone();
        let mock = tokio::spawn(async move {
            let mut dispatched = false;
            let mut killed = false;
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                tokio::io::BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let operation = request["op"].as_str().unwrap();
                let response = match operation {
                    "kill" => {
                        assert_eq!(request["short"], expected_short);
                        killed = true;
                        json!({"ok":true})
                    }
                    "has" => {
                        assert_eq!(request["short"], expected_short);
                        json!({"ok":true,"alive":dispatched})
                    }
                    "dispatch" => {
                        assert!(killed);
                        assert_eq!(request["d"]["short"], expected_short);
                        assert_eq!(request["d"]["sessionId"], expected_session);
                        assert_eq!(
                            request["d"]["env"]["ANTHROPIC_BASE_URL"],
                            "https://gateway.test/gateway/anthropic"
                        );
                        let args = request["d"]["launch"]["args"].as_array().unwrap();
                        assert!(args.iter().any(|a| a == "--settings"));
                        assert!(args.iter().any(|a| a == "--resume"));
                        dispatched = true;
                        json!({"ok":true})
                    }
                    other => panic!("unexpected {other}"),
                };
                write.write_all(format!("{response}\n").as_bytes()).await.unwrap();
                if dispatched && operation == "has" {
                    break;
                }
            }
        });
        let env = super::super::test_support::env_of(&[
            ("ANTHROPIC_AUTH_TOKEN", "cctui_s_example"),
            ("ANTHROPIC_BASE_URL", "https://gateway.test/gateway/anthropic"),
        ]);
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            driver.recover_gateway_auth(&sock, &session, &env),
        )
        .await
        .unwrap()
        .unwrap();
        mock.await.unwrap();
        assert!(job.join("state.json").exists());
        crate::configsweep::remove_session_files(&short);
    }

    fn respawned_status(started_at: i64) -> super::super::StatusSnapshot {
        super::super::StatusSnapshot {
            tempo: Some("active".into()),
            state: Some("running".into()),
            detail: None,
            name: None,
            activity: None,
            model: None,
            effort: None,
            source: Some("respawn".into()),
            version: None,
            started_at: Some(started_at),
            asking: false,
        }
    }

    fn on_disk(tempo: &str, updated_at: &str) -> super::super::StateJson {
        let mut st: super::super::StateJson = serde_json::from_value(json!({})).unwrap();
        st.tempo = Some(tempo.into());
        st.updated_at = Some(updated_at.into());
        st
    }

    #[test]
    fn a_native_respawn_that_never_reported_is_not_busy() {
        // Observed on 2.1.295: respawned 11:35:58.474Z, last write 11:35:58.384Z.
        let started = 1_791_545_758_474;
        let status = respawned_status(started);
        assert!(silent_since_native_respawn(
            &status,
            Some(&on_disk("idle", "2026-10-09T11:35:58.384Z"))
        ));
        // The worker wrote after its respawn: it may be mid-turn.
        assert!(!silent_since_native_respawn(
            &status,
            Some(&on_disk("idle", "2026-10-09T11:35:59.000Z"))
        ));
        // Durable tempo is not idle.
        assert!(!silent_since_native_respawn(
            &status,
            Some(&on_disk("active", "2026-10-09T11:35:58.384Z"))
        ));
        // Missing evidence never relaxes the guard.
        assert!(!silent_since_native_respawn(&status, None));
        assert!(!silent_since_native_respawn(&status, Some(&on_disk("idle", "garbage"))));
        let mut fleet = respawned_status(started);
        fleet.source = Some("fleet".into());
        assert!(!silent_since_native_respawn(
            &fleet,
            Some(&on_disk("idle", "2026-10-09T11:35:58.384Z"))
        ));
        let mut unknown_start = respawned_status(started);
        unknown_start.started_at = None;
        assert!(!silent_since_native_respawn(
            &unknown_start,
            Some(&on_disk("idle", "2026-10-09T11:35:58.384Z"))
        ));
    }

    #[test]
    fn recovery_guard_reads_the_durable_state_of_a_silent_respawn() {
        let (mut driver, _events) = super::super::test_support::driver();
        let short = "aabbccdd";
        let job = driver.cfg.jobs_root.join(short);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId":"s","cwd":"/p","tempo":"idle","state":"stopped","updatedAt":"2026-10-09T11:35:58.384Z"}).to_string(),
        )
        .unwrap();
        driver.last_status.insert(short.into(), respawned_status(1_791_545_758_474));
        assert!(driver.auth_recovery_quiescent(short));
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId":"s","cwd":"/p","tempo":"active","updatedAt":"2026-10-09T11:40:00.000Z"}).to_string(),
        )
        .unwrap();
        assert!(!driver.auth_recovery_quiescent(short));
    }

    #[test]
    fn recovery_requires_both_gateway_keys_and_a_session_token() {
        let mut env = std::collections::BTreeMap::new();
        assert!(!valid_recovery_env(&env));
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), "cctui_s_example".into());
        assert!(!valid_recovery_env(&env));
        env.insert("ANTHROPIC_BASE_URL".into(), "https://gateway.test/gateway/anthropic".into());
        assert!(valid_recovery_env(&env));
        env.insert("ANTHROPIC_AUTH_TOKEN".into(), "provider-token".into());
        assert!(!valid_recovery_env(&env));
    }
}

#[cfg(test)]
mod submit_tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

    use super::*;

    const SPOKEN: &str =
        "<cctui-session-context voice=\"spoken\">\nbody\n</cctui-session-context>\n\nhi";

    fn append_line(transcript: &Path, kind: &str) {
        let mut f = std::fs::OpenOptions::new().append(true).open(transcript).unwrap();
        std::io::Write::write_all(&mut f, format!("{{\"type\":\"{kind}\"}}\n").as_bytes()).unwrap();
    }

    fn write_state(jobs_root: &Path, short: &str, tempo: &str, updated_at_ms: i64) {
        let dir = jobs_root.join(short);
        std::fs::create_dir_all(&dir).unwrap();
        let at = chrono::DateTime::from_timestamp_millis(updated_at_ms)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let state = serde_json::json!({ "tempo": tempo, "updatedAt": at });
        std::fs::write(dir.join("state.json"), state.to_string()).unwrap();
    }

    /// How the worker shows it took a `reply` with no Enter, if it does.
    #[derive(Clone, Copy)]
    enum Taken {
        Never,
        UserLine,
        AnswerStarts,
        Working,
        WorkingBeforeTheReply,
    }

    const EMPTY_SCREEN: &str =
        "\x1b[2J\x1b[1;1H\u{256d}\x1b[2;1H\u{2502} > \u{2502}\x1b[3;1H\u{2570}";
    const DRAFT_SCREEN: &str =
        "\x1b[2J\x1b[1;1H\u{256d}\x1b[2;1H\u{2502} > restored draft \u{2502}\x1b[3;1H\u{2570}";

    /// As claude 2.1.358 draws one: between the marks of a synchronized update.
    const WHOLE_EMPTY: &str = "\x1b[?2026h\x1b[2J\x1b[H\u{2500}\u{2500}\r\n\u{276f}\u{a0}\x1b[7m \x1b[27m\r\n\u{2500}\u{2500}\x1b[?2026l";
    const WHOLE_DRAFT: &str = "\x1b[?2026h\x1b[2J\x1b[H\u{2500}\u{2500}\r\n\u{276f}\u{a0}half a draft\r\n\u{2500}\u{2500}\x1b[?2026l";
    /// The worker draws the rest a little later, but before its screen counts as quiet.
    const PAUSE: &str = "<pause>";
    const LIFE: Option<i64> = Some(7);

    type Log<T> = Arc<Mutex<Vec<T>>>;

    /// A control socket recording each request's op and every keystroke typed
    /// on an attach, which repaints `screen` first. An Enter on an attach
    /// submits; `reply` submits on its own as `taken` says.
    fn fake_daemon(
        sock: &Path,
        transcript: PathBuf,
        state: (PathBuf, String),
        taken: Taken,
        screen: &'static str,
    ) -> (tokio::task::JoinHandle<()>, Log<String>, Log<u8>) {
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let ops = Arc::new(Mutex::new(Vec::new()));
        let seen = ops.clone();
        let typed = Arc::new(Mutex::new(Vec::new()));
        let typed_seen = typed.clone();
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut reader = tokio::io::BufReader::new(read);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let op = request["op"].as_str().unwrap().to_owned();
                seen.lock().unwrap().push(op.clone());
                if op == "reply" {
                    match taken {
                        Taken::UserLine => append_line(&transcript, "user"),
                        Taken::AnswerStarts => append_line(&transcript, "assistant"),
                        Taken::Working => write_state(
                            &state.0,
                            &state.1,
                            "active",
                            chrono::Utc::now().timestamp_millis(),
                        ),
                        Taken::Never | Taken::WorkingBeforeTheReply => {}
                    }
                }
                write.write_all(b"{\"ok\":true}\n").await.unwrap();
                if op != "attach" {
                    continue;
                }
                for (i, part) in screen.split(PAUSE).enumerate() {
                    if i > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    }
                    let _ = write.write_all(part.as_bytes()).await;
                }
                let mut keys = [0_u8; 64];
                while let Ok(n) = reader.read(&mut keys).await {
                    if n == 0 {
                        break;
                    }
                    typed_seen.lock().unwrap().extend_from_slice(&keys[..n]);
                    if keys[..n].contains(&b'\r') {
                        append_line(&transcript, "user");
                    }
                }
            }
        });
        (server, ops, typed)
    }

    fn idle_since(started_at: Option<i64>) -> super::super::StatusSnapshot {
        super::super::StatusSnapshot {
            tempo: Some("idle".into()),
            state: None,
            detail: None,
            name: None,
            activity: None,
            model: None,
            effort: None,
            source: None,
            version: None,
            started_at,
            asking: false,
        }
    }

    async fn deliver(text: &str, known_empty: bool, taken: Taken) -> Vec<String> {
        deliver_onto(WHOLE_EMPTY, text, known_empty, taken).await.0
    }

    /// Deliver `text` to a worker whose attach repaints `screen`; returns the
    /// ops in order and every keystroke typed on an attach.
    async fn deliver_onto(
        screen: &'static str,
        text: &str,
        known_empty: bool,
        taken: Taken,
    ) -> (Vec<String>, Vec<u8>) {
        let known = if known_empty { LIFE } else { None };
        let (sent, ops, typed) = send_onto(screen, text, known, false, taken).await;
        sent.unwrap();
        (ops, typed)
    }

    /// Send `text` to a worker started at [`LIFE`]; `known`: the start of the worker whose
    /// composer the last reply left empty.
    async fn send_onto(
        screen: &'static str,
        text: &str,
        known: Option<i64>,
        busy: bool,
        taken: Taken,
    ) -> (anyhow::Result<()>, Vec<String>, Vec<u8>) {
        send_with(screen, text, known, busy, taken, false).await
    }

    async fn send_with(
        screen: &'static str,
        text: &str,
        known: Option<i64>,
        busy: bool,
        taken: Taken,
        past_line: bool,
    ) -> (anyhow::Result<()>, Vec<String>, Vec<u8>) {
        let (mut driver, _events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{\"type\":\"assistant\"}\n").unwrap();
        let short = format!("s-{}", uuid::Uuid::new_v4());
        driver.transcript_locations.insert(
            short.clone(),
            super::super::TranscriptLocation {
                path: transcript.clone(),
                local_id: "sess".into(),
                cwd: "/project".into(),
                offset_key: "sess".into(),
            },
        );
        socket::note_composer_emptied(&short, socket::keys_epoch(&short), known);
        driver.last_status.insert(short.clone(), idle_since(LIFE));
        let jobs_root = driver.cfg.jobs_root.clone();
        if matches!(taken, Taken::WorkingBeforeTheReply) {
            write_state(&jobs_root, &short, "active", chrono::Utc::now().timestamp_millis() - 5000);
        }
        let (server, ops, typed) =
            fake_daemon(&sock, transcript, (jobs_root, short.clone()), taken, screen);
        let env = std::collections::BTreeMap::default();
        let mut job = driver.reply_job_for(&sock, &short, "sess", text, None, env);
        job.past_line = past_line;
        job.busy = busy;
        let submit = Box::pin(job.submit_text(false));
        let sent = tokio::time::timeout(std::time::Duration::from_secs(10), submit).await.unwrap();
        server.abort();
        assert_eq!(
            socket::take_known_empty(&short, LIFE),
            sent.is_ok(),
            "a submitted reply empties the composer, a failed one leaves nothing known"
        );
        let ops = ops.lock().unwrap().clone();
        let typed = typed.lock().unwrap().clone();
        (sent, ops, typed)
    }

    #[tokio::test]
    async fn a_spoken_prompt_into_an_empty_composer_is_a_look_and_a_reply() {
        assert_eq!(deliver(SPOKEN, true, Taken::UserLine).await, ["attach", "reply"]);
    }

    #[tokio::test]
    async fn a_spoken_prompt_still_clears_a_composer_not_known_empty() {
        let (ops, _) = deliver_onto("", SPOKEN, false, Taken::UserLine).await;
        assert_eq!(ops, ["attach", "attach", "reply"]);
    }

    /// An idle worker whose screen shows an empty composer gets the reply
    /// typed straight in: one probe attach, no keystroke.
    #[tokio::test]
    async fn an_empty_composer_on_screen_skips_the_clear() {
        for text in [SPOKEN, "one line"] {
            let started = std::time::Instant::now();
            let (ops, typed) = deliver_onto(EMPTY_SCREEN, text, false, Taken::UserLine).await;
            assert_eq!(ops, ["attach", "reply"]);
            assert!(typed.is_empty(), "no key may reach an empty composer: {typed:?}");
            assert!(
                started.elapsed() < std::time::Duration::from_secs(1),
                "the skip must stay fast, took {:?}",
                started.elapsed()
            );
        }
    }

    /// A draft on screen, or a screen with no composer row, keeps the exact
    /// clear before the reply.
    #[tokio::test]
    async fn a_draft_or_unreadable_screen_keeps_the_clear() {
        for screen in [DRAFT_SCREEN, "  Read(foo.rs)\n", ""] {
            let (ops, typed) = deliver_onto(screen, "one line", false, Taken::UserLine).await;
            assert_eq!(ops, ["attach", "attach", "reply"], "screen {screen:?}");
            assert_eq!(
                typed,
                b"\x15\x7f".repeat(socket::CLEAR_COMPOSER_LINES),
                "screen {screen:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_spoken_prompt_taken_before_its_user_line_gets_no_enter() {
        let started = std::time::Instant::now();
        assert_eq!(deliver(SPOKEN, true, Taken::Working).await, ["attach", "reply"]);
        assert_eq!(deliver(SPOKEN, true, Taken::AnswerStarts).await, ["attach", "reply"]);
        assert!(started.elapsed() < TAKEN_WAIT, "no wait once the worker took the prompt");
    }

    #[tokio::test]
    async fn a_spoken_prompt_that_does_not_submit_itself_gets_its_enter() {
        assert_eq!(deliver(SPOKEN, true, Taken::Never).await, ["attach", "reply", "attach"]);
        assert_eq!(
            deliver(SPOKEN, true, Taken::WorkingBeforeTheReply).await,
            ["attach", "reply", "attach"],
            "a working tempo written before the reply proves nothing",
        );
    }

    #[tokio::test]
    async fn a_typed_reply_of_several_lines_gets_its_enter_and_no_other_key() {
        for text in ["line one\nline two", "look\n/tmp/a/shot.png\n/tmp/a/other.png"] {
            for taken in [Taken::UserLine, Taken::Working] {
                let (ops, typed) = deliver_onto(WHOLE_EMPTY, text, true, taken).await;
                assert_eq!(ops, ["attach", "reply", "attach"], "{text:?}");
                assert!(typed.iter().all(|&key| key == b'\r'), "{text:?}: {typed:?}");
            }
        }
        assert_eq!(deliver("one line", true, Taken::UserLine).await, ["attach", "reply"]);
    }

    /// Claude redraws within the time a screen needs to count as quiet: who looks until then
    /// sees the draft, who takes the first whole picture does not.
    const EMPTY_THEN_DRAFT: [&str; 3] = [WHOLE_EMPTY, PAUSE, WHOLE_DRAFT];

    fn drawn(parts: &[&str]) -> &'static str {
        Box::leak(parts.concat().into_boxed_str())
    }

    #[tokio::test]
    async fn the_first_whole_picture_is_enough_only_for_the_worker_we_left_empty() {
        let screen = drawn(&EMPTY_THEN_DRAFT);
        for text in [SPOKEN, "one line"] {
            let (sent, ops, typed) = send_onto(screen, text, LIFE, false, Taken::UserLine).await;
            sent.unwrap();
            assert_eq!(ops, ["attach", "reply"], "one look, over at the first picture");
            assert!(typed.is_empty(), "{typed:?}");
            // Never seen, or another process under the same name: just started or resumed.
            for known in [None, Some(6)] {
                let (sent, ops, _) = send_onto(screen, text, known, false, Taken::UserLine).await;
                sent.unwrap();
                assert_eq!(ops, ["attach", "attach", "reply"], "{known:?}: looked until quiet");
            }
        }
    }

    /// Every key typed here would erase or send what somebody has begun to write.
    #[tokio::test]
    async fn a_claude_that_takes_messages_past_the_line_gets_no_key() {
        for screen in [WHOLE_DRAFT, WHOLE_EMPTY, "  Read(foo.rs)\n", ""] {
            for text in ["one line", "line one\nline two", "look\n/tmp/a/shot.png", SPOKEN] {
                for (busy, wanted) in [(false, &["attach", "reply"][..]), (true, &["reply"])] {
                    for taken in [Taken::UserLine, Taken::Never] {
                        let (sent, ops, typed) =
                            send_with(screen, text, None, busy, taken, true).await;
                        sent.unwrap();
                        assert_eq!(ops, wanted, "{text:?} on {screen:?}, busy {busy}");
                        assert!(typed.is_empty(), "{text:?} on {screen:?}: {typed:?}");
                    }
                }
            }
        }
        let menu = drawn(&[
            "\x1b[?2026h\x1b[2J\x1b[HDo you want to proceed?\r\n\u{276f} 1. Yes\r\n  2. No\r\n",
            "Esc to cancel\x1b[?2026l",
        ]);
        let (sent, ops, _) = send_with(menu, "one\ntwo", None, false, Taken::Never, true).await;
        assert!(sent.unwrap_err().is::<socket::QuestionOpen>());
        assert_eq!(ops, ["attach"], "a question is waited for as before");
    }

    #[tokio::test]
    async fn a_draft_in_the_composer_is_never_glued_to_the_message() {
        for text in [SPOKEN, "one line"] {
            let (ops, typed) = deliver_onto(WHOLE_DRAFT, text, true, Taken::UserLine).await;
            assert_eq!(ops, ["attach", "attach", "reply"], "{text:?}");
            assert_eq!(typed, b"\x15\x7f".repeat(socket::CLEAR_COMPOSER_LINES), "{text:?}");
        }
    }

    /// The message before is still in the composer in the first picture and gone in the next.
    #[tokio::test]
    async fn a_message_right_behind_another_waits_for_it_and_erases_nothing() {
        let screen = drawn(&[WHOLE_DRAFT, PAUSE, WHOLE_EMPTY]);
        let (ops, typed) = deliver_onto(screen, "the second", true, Taken::UserLine).await;
        assert_eq!(ops, ["attach", "reply"]);
        assert!(typed.is_empty(), "{typed:?}");
    }

    #[tokio::test]
    async fn a_message_into_a_working_session_is_queued_without_a_look() {
        let (sent, ops, typed) =
            send_onto(WHOLE_DRAFT, "one line", LIFE, true, Taken::UserLine).await;
        sent.unwrap();
        assert_eq!(ops, ["reply"]);
        assert!(typed.is_empty(), "{typed:?}");
    }

    #[tokio::test]
    async fn an_open_menu_is_never_answered_by_a_message() {
        let menus = [
            "Do you want to proceed?\r\n\u{276f} 1. Yes\r\n  2. No\r\nEsc to cancel",
            "Select model\r\n  3. Haiku\r\n\u{276f} 4. Sonnet\r\nEnter to confirm",
            "Do you trust this folder?\r\n\u{276f} 1. Yes, proceed\r\n  2. No, exit\r\nEnter to confirm",
        ];
        for menu in menus {
            let whole = drawn(&["\x1b[?2026h\x1b[2J\x1b[H", menu, "\x1b[?2026l"]);
            // The input is drawn first and the menu after it, in one picture that isn't over yet.
            let begun = drawn(&[
                "\x1b[?2026h\x1b[2J\x1b[H\u{2500}\u{2500}\r\n\u{276f}\u{a0} \r\n\u{2500}\u{2500}\r\n",
                PAUSE,
                menu,
                "\x1b[?2026l",
            ]);
            for screen in [whole, begun] {
                for text in [SPOKEN, "one line"] {
                    let (sent, ops, typed) =
                        send_onto(screen, text, LIFE, false, Taken::UserLine).await;
                    assert!(sent.unwrap_err().is::<socket::QuestionOpen>(), "{menu:?}");
                    assert_eq!(ops, ["attach"], "{menu:?}");
                    assert!(typed.is_empty(), "{menu:?}: {typed:?}");
                }
            }
        }
    }

    #[tokio::test]
    async fn a_message_waits_at_the_folder_trust_dialog_of_a_worker_that_counts_as_active() {
        let screen = drawn(&[
            "\x1b[?2026h\x1b[2J\x1b[HDo you trust this folder?\r\n\u{276f} 1. Yes, proceed\r\n",
            "  2. No, exit\r\nEnter to confirm\x1b[?2026l",
        ]);
        for (at_dialog, wanted) in [(true, ["attach"]), (false, ["reply"])] {
            let (mut driver, _events) = super::super::test_support::driver();
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("control.sock");
            let short = format!("s-{}", uuid::Uuid::new_v4());
            driver.last_status.insert(
                short.clone(),
                super::super::StatusSnapshot {
                    tempo: Some("active".into()),
                    version: Some("2.1.358".into()),
                    ..idle_since(LIFE)
                },
            );
            driver.attach.set_trust_prompt(&short, at_dialog);
            let state = (driver.cfg.jobs_root.clone(), short.clone());
            let transcript = dir.path().join("session.jsonl");
            let (server, ops, typed) = fake_daemon(&sock, transcript, state, Taken::Never, screen);
            let env = std::collections::BTreeMap::default();
            let job = driver.reply_job_for(&sock, &short, "sess", "one\ntwo", None, env);
            let sent = Box::pin(job.submit_text(false)).await;
            server.abort();
            assert_eq!(sent.is_err(), at_dialog, "{sent:?}");
            assert_eq!(*ops.lock().unwrap(), wanted, "at the dialog: {at_dialog}");
            assert!(typed.lock().unwrap().is_empty(), "no key reaches the worker");
        }
    }

    #[tokio::test]
    async fn a_resumed_worker_is_not_known() {
        let (driver, _events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let short = format!("s-{}", uuid::Uuid::new_v4());
        socket::note_composer_emptied(&short, socket::keys_epoch(&short), LIFE);
        let env = std::collections::BTreeMap::default();
        let launcher = driver.launcher();
        let ended = async {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            tokio::io::BufReader::new(read).read_line(&mut line).await.unwrap();
            write.write_all(b"{\"ok\":true,\"alive\":false}\n").await.unwrap();
        };
        let resume = Box::pin(launcher.resume_if_hibernated(&sock, &short, "sess", &env));
        let (resumed, ()) = tokio::join!(resume, ended);
        assert!(resumed.is_err(), "nothing on disk to resume");
        assert!(!socket::take_known_empty(&short, LIFE));
    }

    #[test]
    fn only_a_working_tempo_written_since_the_reply_counts() {
        let state = |tempo: &str, at: &str| {
            let mut st: super::super::StateJson = serde_json::from_value(json!({})).unwrap();
            st.tempo = Some(tempo.into());
            st.updated_at = Some(at.into());
            st
        };
        let sent = chrono::DateTime::parse_from_rfc3339("2026-10-22T03:20:00.500Z")
            .unwrap()
            .timestamp_millis();
        assert!(working_since(Some(&state("active", "2026-10-22T03:20:00.512Z")), sent));
        assert!(!working_since(Some(&state("active", "2026-10-22T03:20:00.499Z")), sent));
        assert!(!working_since(Some(&state("idle", "2026-10-22T03:20:01.000Z")), sent));
        assert!(!working_since(Some(&state("active", "not a time")), sent));
        assert!(!working_since(None, sent));
    }
}

#[cfg(test)]
mod refused_tests {
    use super::socket;
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};

    /// The text never reached the worker: no Enter may follow, and the sender
    /// must not be told that it arrived.
    const LIFE: Option<i64> = Some(7);

    #[tokio::test]
    async fn a_refused_reply_is_an_error_and_gets_no_enter() {
        let (driver, _events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let short = format!("s-{}", uuid::Uuid::new_v4());
        for text in ["one line", "two\nlines"] {
            let env = std::collections::BTreeMap::default();
            let mut job = driver.reply_job_for(&sock, &short, "sess", text, None, env);
            job.busy = true;
            job.started = LIFE;
            socket::note_composer_emptied(&short, socket::keys_epoch(&short), LIFE);
            let refuse = async {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                tokio::io::BufReader::new(read).read_line(&mut line).await.unwrap();
                assert!(line.contains("\"reply\""), "{line}");
                let ack = "{\"ok\":false,\"code\":\"ENOJOB\",\"error\":\"no such job\"}\n";
                write.write_all(ack.as_bytes()).await.unwrap();
            };
            let (sent, ()) = tokio::join!(Box::pin(job.submit_text(false)), refuse);
            assert!(sent.unwrap_err().to_string().contains("ENOJOB"), "{text:?}");
            assert!(!socket::take_known_empty(&short, LIFE), "{text:?}");
            let more = std::time::Duration::from_millis(50);
            assert!(tokio::time::timeout(more, listener.accept()).await.is_err(), "{text:?}");
        }
    }
}

#[cfg(test)]
mod restart_tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    const RESTARTING: &str =
        "{\"ok\":false,\"code\":\"ERESPAWNING\",\"error\":\"the session is still starting\"}\n";

    const TRUST: &str = "\x1b[?2026h\x1b[2J\x1b[HDo you trust this folder?\r\n\u{276f} 1. Yes, \
         proceed\r\n  2. No, exit\r\nEnter to confirm\x1b[?2026l";

    /// Refuses the first `refused` replies as claude 2.1.358 does, and shows `screen` to whoever
    /// attaches; returns every op it got.
    fn restarting_daemon(
        sock: &std::path::Path,
        refused: usize,
        screen: &'static str,
    ) -> (tokio::task::JoinHandle<()>, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let ops = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&ops);
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                let mut reader = tokio::io::BufReader::new(read);
                reader.read_line(&mut line).await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let op = request["op"].as_str().unwrap().to_owned();
                let ack = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(op.clone());
                    let replies = seen.iter().filter(|op| *op == "reply").count();
                    if op == "reply" && replies <= refused {
                        RESTARTING
                    } else {
                        "{\"ok\":true,\"alive\":true}\n"
                    }
                };
                write.write_all(ack.as_bytes()).await.unwrap();
                if op == "attach" && !screen.is_empty() {
                    let _ = write.write_all(screen.as_bytes()).await;
                    let mut keys = Vec::new();
                    let _ = reader.read_to_end(&mut keys).await;
                    seen.lock().unwrap().extend((!keys.is_empty()).then(|| "keys".to_owned()));
                }
            }
        });
        (server, ops)
    }

    async fn send(refused: usize) -> (anyhow::Result<()>, usize, Vec<String>) {
        send_onto(refused, "").await
    }

    async fn send_onto(
        refused: usize,
        screen: &'static str,
    ) -> (anyhow::Result<()>, usize, Vec<String>) {
        let (driver, mut events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let (server, ops) = restarting_daemon(&sock, refused, screen);
        let short = format!("s-{}", uuid::Uuid::new_v4());
        let mut job = driver.reply_job_for(
            &sock,
            &short,
            "sess",
            "hi",
            None,
            std::collections::BTreeMap::default(),
        );
        job.busy = true;
        let sent = Box::pin(job.deliver()).await;
        if let Err(err) = &sent {
            job.say_undelivered(err).await;
        }
        server.abort();
        let mut said = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let AdapterEvent::Message { payload, .. } = event {
                said.push(payload["text"].as_str().unwrap().to_owned());
            }
        }
        let replies = ops.lock().unwrap().iter().filter(|op| *op == "reply").count();
        (sent, replies, said)
    }

    #[tokio::test]
    async fn a_message_waits_for_the_restart_and_arrives_once() {
        let (sent, replies, said) = send(3).await;
        sent.unwrap();
        assert_eq!((replies, said), (4, Vec::new()), "three refused, one taken");
    }

    #[tokio::test]
    async fn a_session_that_does_not_come_back_returns_the_message_visibly() {
        let (sent, _, said) = send(usize::MAX).await;
        let err = sent.unwrap_err();
        assert!(err.is::<NotBack>(), "{err}");
        assert_eq!(said, [NOT_BACK_TEXT]);
    }

    #[tokio::test]
    async fn nothing_is_typed_into_a_dialog_the_new_worker_stands_in() {
        let (sent, replies, _) = send_onto(1, TRUST).await;
        assert!(sent.unwrap_err().is::<socket::QuestionOpen>());
        assert_eq!(replies, 1, "the refused one alone");
    }
}

#[cfg(test)]
mod hookless_form_tests {
    use std::sync::{Arc, Mutex};

    use cctui_proto::adapter::AdapterEvent;
    use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

    use super::{AskOpened, socket};

    type Log<T> = Arc<Mutex<Vec<T>>>;

    /// A claude daemon whose roster lists `short` with `live_needs`, and
    /// which records every op and every key typed on an attach.
    fn fake_daemon(
        sock: &std::path::Path,
        short: String,
        live_needs: Option<&'static str>,
    ) -> (tokio::task::JoinHandle<()>, Log<String>, Log<u8>) {
        fake_screen(sock, short, live_needs, "")
    }

    /// The same daemon with `screen` drawn on every attach.
    fn fake_screen(
        sock: &std::path::Path,
        short: String,
        live_needs: Option<&'static str>,
        screen: &'static str,
    ) -> (tokio::task::JoinHandle<()>, Log<String>, Log<u8>) {
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let (ops, typed) = (Log::default(), Log::default());
        let (seen, keys_seen) = (ops.clone(), typed.clone());
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut reader = tokio::io::BufReader::new(read);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let op = request["op"].as_str().unwrap().to_owned();
                seen.lock().unwrap().push(op.clone());
                let tempo = if live_needs.is_some() { "blocked" } else { "idle" };
                let resp = match op.as_str() {
                    "has" => serde_json::json!({"ok": true, "alive": true}),
                    "list" => serde_json::json!({"ok": true, "jobs": [
                        {"short": short, "tempo": tempo, "needs": live_needs}
                    ]}),
                    _ => serde_json::json!({"ok": true}),
                };
                write.write_all(format!("{resp}\n").as_bytes()).await.unwrap();
                if op != "attach" {
                    continue;
                }
                let _ = write.write_all(screen.as_bytes()).await;
                let mut keys = [0_u8; 64];
                while let Ok(n) = reader.read(&mut keys).await {
                    if n == 0 {
                        break;
                    }
                    keys_seen.lock().unwrap().extend_from_slice(&keys[..n]);
                }
            }
        });
        (server, ops, typed)
    }

    /// Deliver `text` while the last poll saw a hookless question form and
    /// the live roster shows `live_needs`.
    async fn deliver(
        text: &str,
        live_needs: Option<&'static str>,
    ) -> (anyhow::Result<()>, Vec<String>, Vec<u8>) {
        let (mut driver, _events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let short = format!("s-{}", uuid::Uuid::new_v4());
        driver.last_status.insert(
            short.clone(),
            super::super::StatusSnapshot {
                tempo: Some("blocked".into()),
                state: None,
                detail: None,
                name: None,
                activity: None,
                model: None,
                effort: None,
                source: None,
                version: None,
                started_at: None,
                asking: true,
            },
        );
        let (server, ops, typed) = fake_daemon(&sock, short.clone(), live_needs);
        let env = std::collections::BTreeMap::default();
        let job = driver.reply_job_for(&sock, &short, "sess", text, None, env);
        let delivered = Box::pin(job.deliver());
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(10), delivered).await.unwrap();
        server.abort();
        socket::note_composer_emptied(&short, socket::keys_epoch(&short), None);
        let ops = ops.lock().unwrap().clone();
        let typed = typed.lock().unwrap().clone();
        (result, ops, typed)
    }

    /// Answer `request` while the last poll saw the prompt for `rm` and the
    /// screen now shows `live_needs`.
    async fn approve(request: &str, live_needs: &'static str) -> (anyhow::Result<()>, Vec<u8>) {
        let (mut driver, _events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let short = format!("s-{}", uuid::Uuid::new_v4());
        driver.short_by_session.insert("sess".into(), short.clone());
        let seen = Some("approve Bash: rm -rf build");
        driver.reconcile_permission(&short, "sess", Some("blocked"), seen, None).await;
        let request = request.replace("SHORT", &short);
        let (server, _ops, typed) = fake_daemon(&sock, short, Some(live_needs));
        let answered = driver.answer_permission(&sock, "sess", &request, true).await;
        server.abort();
        let typed = typed.lock().unwrap().clone();
        (answered, typed)
    }

    #[tokio::test]
    async fn an_approval_only_reaches_the_prompt_it_was_given_for() {
        let (rm, test) = ("approve Bash: rm -rf build", "approve Bash: cargo test");
        let (answered, typed) = approve("SHORT#perm1", rm).await;
        answered.unwrap();
        assert_eq!(typed, b"1\r");

        // The card of a hook that died with the daemon before this one.
        let (answered, typed) = approve("sess-4242", rm).await;
        assert!(answered.unwrap_err().to_string().contains("no key was sent"));
        assert!(typed.is_empty(), "the click on one card approved another command: {typed:?}");

        // Its own prompt was answered in the terminal a moment ago.
        let (answered, typed) = approve("SHORT#perm1", test).await;
        assert!(answered.is_err());
        assert!(typed.is_empty(), "the next prompt was approved unseen: {typed:?}");
    }

    #[tokio::test]
    async fn a_card_of_an_earlier_daemon_answers_no_prompt_of_the_next_one() {
        let prompts = ["approve Bash: rm -rf build", "approve Bash: cargo test"];
        let (old, _old_events) = super::super::test_support::driver();
        let mut ids = Vec::new();
        for needs in prompts {
            let (events, _rx) = tokio::sync::mpsc::channel(8);
            let (_tx, commands) = tokio::sync::mpsc::channel(8);
            let stop = tokio_util::sync::CancellationToken::new();
            let mut daemon = super::super::Driver::new(old.cfg.clone(), events, commands, stop);
            daemon.reconcile_permission("s", "sess", Some("blocked"), Some(needs), None).await;
            ids.push(daemon.pending_perms["s"].request_id.clone());
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_ne!(ids[0], ids[1], "the page would show one prompt and approve the other");
    }

    #[tokio::test]
    async fn a_prompt_whose_answer_did_not_get_through_is_raised_again() {
        let (mut driver, mut events) = super::super::test_support::driver();
        let needs = Some("approve Bash: rm -rf build");
        driver.short_by_session.insert("sess".into(), "s".to_owned());
        driver.reconcile_permission("s", "sess", Some("blocked"), needs, None).await;
        let nowhere = std::path::Path::new("/nonexistent/control.sock");
        driver.answer_permission(nowhere, "sess", "s#perm1", true).await.unwrap_err();
        driver.reconcile_permission("s", "sess", Some("blocked"), needs, None).await;
        let seen: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .filter_map(|event| match event {
                cctui_proto::adapter::AdapterEvent::PermissionRequest { request_id, .. } => {
                    Some(("asked", request_id))
                }
                cctui_proto::adapter::AdapterEvent::PermissionResolved { request_id, .. } => {
                    Some(("closed", request_id))
                }
                _ => None,
            })
            .collect();
        let id = |n: u8| format!("s#perm{n}");
        assert_eq!(seen, [("asked", id(1)), ("closed", id(1)), ("asked", id(2))]);
    }

    /// What the person who pressed "Allow" hears when it reached no prompt.
    #[tokio::test]
    async fn an_answer_that_reaches_no_prompt_says_so() {
        for (request, live_needs) in [
            ("SHORT#perm1", "approve Bash: cargo test"),
            ("sess-4242", "approve Bash: rm -rf build"),
        ] {
            let (mut driver, mut events) = super::super::test_support::driver();
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("control.sock");
            let short = format!("s-{}", uuid::Uuid::new_v4());
            driver.short_by_session.insert("sess".into(), short.clone());
            let seen = Some("approve Bash: rm -rf build");
            driver.reconcile_permission(&short, "sess", Some("blocked"), seen, None).await;
            let request = request.replace("SHORT", &short);
            let (server, _ops, typed) = fake_daemon(&sock, short, Some(live_needs));
            assert!(driver.answer_permission(&sock, "sess", &request, true).await.is_err());
            server.abort();
            assert!(typed.lock().unwrap().is_empty());
            let told = std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
                matches!(event, AdapterEvent::PermissionNotPending { request_id, .. }
                    if request_id == request)
            });
            assert!(told, "{request} on {live_needs}");
        }
    }

    #[tokio::test]
    async fn an_answered_prompt_takes_no_second_answer() {
        let (mut driver, _events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let short = format!("s-{}", uuid::Uuid::new_v4());
        driver.short_by_session.insert("sess".into(), short.clone());
        let needs = Some("approve Write: notes.md");
        let (server, _ops, typed) = fake_daemon(&sock, short.clone(), needs);
        let id = format!("{short}#perm1");
        driver.reconcile_permission(&short, "sess", Some("blocked"), needs, None).await;
        driver.answer_permission(&sock, "sess", &id, true).await.unwrap();
        let again = driver.answer_permission(&sock, "sess", &id, true).await;
        server.abort();
        assert!(again.unwrap_err().to_string().contains("answered already"));
        assert_eq!(*typed.lock().unwrap(), b"1\r", "a second device approved the next prompt");
    }

    #[tokio::test]
    async fn the_next_prompt_with_the_same_text_gets_a_card_and_keys_only_on_a_menu() {
        let menu = " Do you want to proceed?\r\n \u{276f} 1. Yes\r\n   2. No\r\n";
        let input = "\x1b[2J\x1b[1;1H\u{256d}\x1b[2;1H\u{2502} > a draft \u{2502}\x1b[3;1H\u{2570}";
        for (screen, open) in [(menu, true), (input, false), ("  Read(foo.rs)\r\n", false)] {
            let (mut driver, _events) = super::super::test_support::driver();
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("control.sock");
            let short = format!("s-{}", uuid::Uuid::new_v4());
            driver.short_by_session.insert("sess".into(), short.clone());
            let needs = Some("approve Write: notes.md");
            let (server, _ops, typed) = fake_screen(&sock, short.clone(), needs, screen);
            let id = |n: u8| format!("{short}#perm{n}");

            driver.reconcile_permission(&short, "sess", Some("blocked"), needs, None).await;
            driver.answer_permission(&sock, "sess", &id(1), true).await.unwrap();
            tokio::time::sleep(super::super::ANSWER_SETTLES * 2).await;
            driver.reconcile_permission(&short, "sess", Some("blocked"), needs, None).await;
            let answered = driver.answer_permission(&sock, "sess", &id(2), true).await;
            assert_eq!(answered.is_ok(), open, "{screen:?}: {answered:?}");
            let keys: &[u8] = if open { b"1\r1\r" } else { b"1\r" };
            assert_eq!(*typed.lock().unwrap(), keys, "{screen:?}");

            tokio::time::sleep(super::super::ANSWER_SETTLES * 3).await;
            driver.reconcile_permission(&short, "sess", Some("blocked"), needs, None).await;
            assert_eq!(driver.pending_perms[&short].request_id, id(3), "{screen:?}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn a_reply_dismisses_a_question_form_no_hook_reported() {
        let (result, ops, typed) =
            deliver("B2, ship it", Some("answer: Which runner? (B1 · B2)")).await;
        result.unwrap();
        assert_eq!(ops, ["has", "list", "list", "attach", "reply"]);
        assert_eq!(typed, b"\x1b", "the form goes before the text lands");
    }

    const WORKING: &str =
        "\x1b[2J\x1b[H\u{2500}\u{2500}\r\n\u{276f}\u{a0}\r\n\u{2500}\u{2500}\r\n esc to interrupt";
    /// Recorded from claude 2.1.358.
    const PLAN: &str = include_str!("../fixtures/menu_plan_2.1.358.bin");
    const BASH: &str =
        "\x1b[2J\x1b[HDo you want to proceed?\r\n\u{276f} 1. Yes\r\n  2. No\r\n Esc to cancel";
    const RUNNER: &str =
        "\x1b[2J\x1b[HWhich runner?\r\n\u{276f} 1. Yes\r\n  2. No\r\n Esc to cancel";

    struct Answered {
        result: anyhow::Result<()>,
        said: bool,
        typed: Vec<u8>,
        /// The card is still answerable.
        kept: bool,
        notices: usize,
    }

    /// Answer the card of `asked` while the live roster shows `needs` and the terminal `screen`.
    async fn answer_card(
        asked: serde_json::Value,
        pick: Option<usize>,
        needs: Option<&'static str>,
        screen: &'static str,
    ) -> Answered {
        let (driver, mut events) = super::super::test_support::driver();
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let short = format!("s-{}", uuid::Uuid::new_v4());
        driver.pending_asks.lock().unwrap().insert("sess".into(), Some(asked));
        let (server, ops, typed) = fake_screen(&sock, short.clone(), needs, screen);
        let picks = pick.map(|p| vec![vec![p]]);
        let env = std::collections::BTreeMap::default();
        let job = driver.reply_job_for(&sock, &short, "sess", "words", picks, env);
        let delivered = Box::pin(job.deliver());
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(10), delivered).await.unwrap();
        server.abort();
        let mut notices = 0;
        while let Ok(event) = events.try_recv() {
            notices +=
                usize::from(matches!(event, cctui_proto::adapter::AdapterEvent::Message { .. }));
        }
        let kept = driver.pending_asks.lock().unwrap().contains_key("sess");
        let said = ops.lock().unwrap().contains(&"reply".to_owned());
        let typed = typed.lock().unwrap().clone();
        Answered { result, said, typed, kept, notices }
    }

    fn plan() -> serde_json::Value {
        super::super::super::plan_form_questions()
    }

    fn runner() -> serde_json::Value {
        serde_json::json!([{ "question": "Which runner?", "options": [{"label":"Yes"},{"label":"No"}] }])
    }

    #[tokio::test]
    async fn a_pick_reaches_its_own_dialog() {
        for (asked, pick, needs, screen, keys) in [
            (plan(), 1, Some("approve plan"), "", b"2"),
            (plan(), 1, None, PLAN, b"2"),
            (plan(), 2, Some("approve plan"), "", b"\x1b"),
            (plan(), 2, None, PLAN, b"\x1b"),
            (runner(), 0, Some("answer: Which runner? (Yes \u{b7} No)"), "", b"1"),
            (runner(), 0, None, RUNNER, b"1"),
        ] {
            let a = answer_card(asked, Some(pick), needs, screen).await;
            a.result.unwrap();
            assert_eq!(a.typed, keys, "{needs:?}");
            assert!(!a.said && !a.kept && a.notices == 0);
        }
    }

    #[tokio::test]
    async fn a_late_yes_to_a_plan_approves_no_other_prompt_and_types_nothing() {
        for (needs, screen) in [(Some("approve Bash: rm -rf build"), BASH), (None, WORKING)] {
            for pick in [0, 1, 2] {
                let a = answer_card(plan(), Some(pick), needs, screen).await;
                a.result.unwrap();
                assert!(a.typed.is_empty(), "{pick} {needs:?}: {:?}", a.typed);
                assert!(!a.said && !a.kept);
                assert_eq!(a.notices, 1, "the timeline says so");
            }
        }
    }

    #[tokio::test]
    async fn a_late_pick_of_a_question_is_said_in_words() {
        let a = answer_card(runner(), Some(0), None, WORKING).await;
        a.result.unwrap();
        assert!(a.said && !a.kept);
        assert!(!a.typed.contains(&b'1') && !a.typed.contains(&0x1b), "{:?}", a.typed);
    }

    #[tokio::test]
    async fn late_words_stop_no_work() {
        for asked in [plan(), runner()] {
            let a = answer_card(asked, None, None, WORKING).await;
            a.result.unwrap();
            assert!(a.said, "the words still arrive");
            assert!(!a.typed.contains(&0x1b), "an ESC would abort the turn: {:?}", a.typed);
        }
    }

    #[test]
    fn a_question_is_known_by_its_beginning_or_its_end() {
        let asked = serde_json::json!([{ "question": "Should the nightly build run there as well, although it is slower and shares its disk?" }]);
        assert!(super::shows("Should the nightly build run there as well,\n1. Yes\n2. No", &asked));
        assert!(super::shows("is slower andsharesits\ndisk?\n1. Yes\n2. No", &asked));
        assert!(!super::shows("Do you want to proceed?\n1. Yes\n2. No", &asked));
        assert!(!super::shows("1. Yes\n2. No", &serde_json::json!([{ "question": "" }])));
    }

    #[tokio::test]
    async fn an_answer_whose_dialog_cannot_be_seen_types_nothing_and_keeps_the_card() {
        for asked in [plan(), runner()] {
            for (pick, screen) in [(Some(0), ""), (Some(0), BASH), (None, ""), (None, BASH)] {
                let a = answer_card(asked.clone(), pick, None, screen).await;
                assert!(a.result.unwrap_err().is::<super::NotSeen>());
                assert!(a.typed.is_empty() && !a.said && a.kept);
            }
        }
    }

    #[tokio::test]
    async fn a_form_already_closed_on_screen_gets_no_escape() {
        let (result, ops, typed) = deliver("B2, ship it", None).await;
        result.unwrap();
        assert_eq!(
            ops,
            ["has", "list", "attach", "attach", "attach", "reply"],
            "looks for another prompt"
        );
        assert!(typed.is_empty(), "an ESC would abort the running turn: {typed:?}");
    }

    fn job(tempo: &str, needs: Option<&str>) -> super::super::LiveSnapshot {
        serde_json::from_value(serde_json::json!({
            "short": "abcd1234",
            "tempo": tempo,
            "needs": needs,
        }))
        .unwrap()
    }

    #[test]
    fn only_an_open_question_form_counts_as_asking() {
        assert!(super::asking(&job("blocked", Some("answer: Which runner? (B1 · B2 · B3)"))));
        assert!(super::asking(&job("blocked", Some("answer question"))));
        assert!(!super::asking(&job("idle", None)));
        assert!(!super::asking(&job("active", None)));
        assert!(!super::asking(&job("blocked", Some("approve Bash: ls"))));
        assert!(!super::asking(&job("blocked", Some("approve plan"))));
        assert!(!super::asking(&job("blocked", Some("answering the review"))));
        assert!(!super::asking(&job("blocked", None)));
        let mut dying = job("blocked", Some("answer question"));
        dying.dying = true;
        assert!(!super::asking(&dying));
    }

    #[tokio::test]
    async fn a_peer_message_waits_out_a_hookless_question_form() {
        let peer = "<cctui-peer-message from=\"x\">hi</cctui-peer-message>";
        let (result, ops, typed) = deliver(peer, Some("answer question")).await;
        assert!(result.unwrap_err().is::<AskOpened>());
        assert_eq!(ops, ["has", "list"]);
        assert!(typed.is_empty());
    }
}

#[cfg(test)]
mod live_after_end_recovery_tests {
    use super::super::settings::ConfigRootOverride;
    use super::*;

    type Seen = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

    const AUTH_FAILURE: &str = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"API Error: 401 Invalid bearer token"}]}}"#;
    const GATEWAY: &str = "https://gateway.test/gateway/anthropic";

    fn fresh_env() -> std::collections::BTreeMap<String, String> {
        super::super::test_support::env_of(&[
            ("ANTHROPIC_AUTH_TOKEN", "cctui_s_fresh"),
            ("ANTHROPIC_BASE_URL", GATEWAY),
        ])
    }

    /// A claude control socket whose worker reads dead until a `dispatch`
    /// arrives. Every request is kept.
    fn worker_socket(sock: &std::path::Path) -> Seen {
        use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let seen = Seen::default();
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                if tokio::io::BufReader::new(read).read_line(&mut line).await.is_err() {
                    continue;
                }
                let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap_or_default();
                let dispatched = {
                    let mut log = log.lock().unwrap();
                    log.push(req.clone());
                    log.iter().any(|r| r["op"] == "dispatch")
                };
                let reply = match req["op"].as_str() {
                    Some("has") => json!({"ok": true, "alive": dispatched}),
                    _ => json!({"ok": true}),
                };
                let _ = write.write_all(format!("{reply}\n").as_bytes()).await;
            }
        });
        seen
    }

    /// A server answering `token-valid` with `valid` and any other call with an
    /// unbound gateway env. Every request line is kept.
    fn fake_server(valid: bool) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            while let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let line = request.lines().next().unwrap_or_default().to_owned();
                let body = if line.contains("/token-valid") {
                    json!({ "valid": valid }).to_string()
                } else {
                    serde_json::to_string(&cctui_proto::api::GatewayEnvResponse::default()).unwrap()
                };
                log.lock().unwrap().push(request);
                let _ = write!(
                    sock,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn write_state(driver: &Driver, short: &str, session: &str) {
        let job = driver.cfg.jobs_root.join(short);
        std::fs::create_dir_all(&job).unwrap();
        std::fs::write(
            job.join("state.json"),
            json!({"sessionId": session, "cwd": "/project"}).to_string(),
        )
        .unwrap();
    }

    fn write_transcript(driver: &Driver, session: &str, lines: &[&str]) {
        let path = transcript::transcript_path(&driver.cfg.projects_root, "/project", session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.join("\n")).unwrap();
    }

    fn hold_token(cfg: &std::path::Path, short: &str, token: &str) {
        std::fs::create_dir_all(cfg).unwrap();
        std::fs::write(
            cfg.join(format!("hook-settings-{short}.json")),
            json!({"env": {"ANTHROPIC_AUTH_TOKEN": token, "ANTHROPIC_BASE_URL": GATEWAY}})
                .to_string(),
        )
        .unwrap();
    }

    fn crash_detail(
        events: &mut tokio::sync::mpsc::Receiver<AdapterEvent>,
        local_id: &str,
    ) -> String {
        match events.try_recv() {
            Ok(AdapterEvent::SessionEnded {
                local_id: ended,
                reason: super::super::EndReason::Crashed { detail },
            }) if ended == local_id => detail,
            other => panic!("expected a crashed end for {local_id}, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn first_turn_after_idle_end_recovers_with_fresh_token() {
        let (mut driver, mut events) = super::super::test_support::driver();
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let _root = ConfigRootOverride::set(&cfg);
        let (url, requests) = fake_server(false);
        driver.server = Some(crate::client::ServerClient::new(url));
        driver.machine_key = Some("machine-key".to_owned());
        let session = uuid::Uuid::new_v4().to_string();
        let short = session[..8].to_owned();
        write_state(&driver, &short, &session);
        write_transcript(
            &driver,
            &session,
            &[
                r#"{"type":"user","message":{"content":"hi"}}"#,
                r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Done"}]}}"#,
            ],
        );
        hold_token(&cfg, &short, "cctui_s_revoked");
        let sock = tmp.path().join("claude.sock");
        let ops = worker_socket(&sock);

        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            driver.recover_auth_for_reply(&sock, &session, &fresh_env(), false),
        )
        .await
        .expect("recovery finishes")
        .expect("the first turn after the end recovers");

        let ops = ops.lock().unwrap().clone();
        assert!(ops.iter().any(|r| r["op"] == "kill" && r["short"] == short.as_str()), "{ops:?}");
        let dispatch = ops.iter().find(|r| r["op"] == "dispatch").expect("the worker was resumed");
        assert_eq!(dispatch["d"]["sessionId"], session.as_str());
        assert_eq!(dispatch["d"]["env"]["ANTHROPIC_AUTH_TOKEN"], "cctui_s_fresh");
        let held_hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"cctui_s_revoked"));
        let requests = requests.lock().unwrap().clone();
        let asked = requests
            .iter()
            .find(|r| r.contains("/token-valid"))
            .expect("the held token was checked");
        assert!(asked.contains(&held_hash), "{asked}");
        assert!(requests.iter().all(|r| !r.contains("cctui_s_revoked")), "the token never travels");
        assert!(events.try_recv().is_err(), "a recovered session does not end");
    }

    #[tokio::test]
    async fn a_held_token_the_server_still_accepts_is_left_alone() {
        let (mut driver, _events) = super::super::test_support::driver();
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("cfg");
        let _root = ConfigRootOverride::set(&cfg);
        let (url, _requests) = fake_server(true);
        driver.server = Some(crate::client::ServerClient::new(url));
        driver.machine_key = Some("machine-key".to_owned());
        let session = uuid::Uuid::new_v4().to_string();
        let short = session[..8].to_owned();
        write_state(&driver, &short, &session);
        hold_token(&cfg, &short, "cctui_s_live");

        driver
            .recover_auth_for_reply(
                std::path::Path::new("/nonexistent/socket"),
                &session,
                &fresh_env(),
                false,
            )
            .await
            .expect("a valid token needs no recovery");
    }

    #[tokio::test]
    async fn refused_recovery_surfaces_a_visible_failure() {
        let (mut driver, mut events) = super::super::test_support::driver();
        let session = uuid::Uuid::new_v4().to_string();
        let short = session[..8].to_owned();
        write_state(&driver, &short, &session);
        write_transcript(&driver, &session, &[AUTH_FAILURE]);
        let sock = std::path::Path::new("/nonexistent/socket");

        let err = driver
            .recover_auth_for_reply(sock, &session, &std::collections::BTreeMap::new(), true)
            .await
            .expect_err("no credential, no recovery");
        assert!(err.to_string().contains("no complete gateway credential"), "{err}");
        let detail = crash_detail(&mut events, &session);
        assert!(detail.contains("no complete gateway credential"), "{detail}");
        assert!(driver.cfg.jobs_root.join(&short).join("state.json").exists());

        driver.last_status.insert(
            short,
            super::super::StatusSnapshot {
                tempo: Some("active".into()),
                state: None,
                detail: None,
                name: None,
                activity: None,
                model: None,
                effort: None,
                source: None,
                version: None,
                started_at: None,
                asking: false,
            },
        );
        driver
            .recover_auth_for_reply(sock, &session, &fresh_env(), true)
            .await
            .expect("a busy worker still gets the reply");
        assert!(events.try_recv().is_err(), "a deferred recovery does not end the session");
    }

    #[tokio::test]
    async fn spare_worker_without_state_json_recovers_or_fails_visibly() {
        let (driver, mut events) = super::super::test_support::driver();
        let tmp = tempfile::tempdir().unwrap();
        let _root = ConfigRootOverride::set(&tmp.path().join("cfg"));
        let session = uuid::Uuid::new_v4().to_string();
        let short = session[..8].to_owned();
        let first =
            json!({"type":"user","cwd":"/project","sessionId":session,"message":{"content":"hi"}})
                .to_string();
        write_transcript(&driver, &session, &[&first, AUTH_FAILURE]);
        assert!(!driver.cfg.jobs_root.join(&short).join("state.json").exists());
        let sock = tmp.path().join("claude.sock");
        let ops = worker_socket(&sock);

        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            driver.recover_auth_for_reply(&sock, &session, &fresh_env(), true),
        )
        .await
        .expect("recovery finishes")
        .expect("the identity comes from the session's transcript");
        let ops = ops.lock().unwrap().clone();
        let dispatch = ops.iter().find(|r| r["op"] == "dispatch").expect("the worker was resumed");
        assert_eq!(dispatch["d"]["short"], short.as_str());
        assert_eq!(dispatch["d"]["sessionId"], session.as_str());
        assert_eq!(dispatch["d"]["cwd"], "/project");
        assert!(events.try_recv().is_err());

        let orphan = uuid::Uuid::new_v4().to_string();
        let err = driver
            .recover_auth_for_reply(&sock, &orphan, &fresh_env(), true)
            .await
            .expect_err("nothing identifies the worker");
        assert!(err.to_string().contains("no saved job identity"), "{err}");
        let detail = crash_detail(&mut events, &orphan);
        assert!(detail.contains("no saved job identity"), "{detail}");
    }
}
