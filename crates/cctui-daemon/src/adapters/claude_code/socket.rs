//! Newline-delimited JSON client for the `claude daemon` control socket.
//!
//! Wire format: one UTF-8 JSON object per line. Most ops are one-request /
//! one-response on a fresh connection; `subscribe` and `attach` keep the
//! connection open and stream multiple response lines.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use super::{ask_dialog, composer};

/// PTY read-buffer size. Heap-allocated at every call site: these buffers live
/// across awaits, and an inline array makes the reply future large enough to
/// trip `clippy::large_futures` several frames up.
const READ_BUF: usize = 8192;

/// Control-socket ops that the claude daemon gates behind the control key.
/// Read ops (`ping`/`list`/`has`/`kill`) are ungated; only the
/// mutating `dispatch`/`reply`/`attach` ops are rejected with `EAUTH` when no
/// `auth` is presented. The daemon's request schema is a strict discriminated
/// union, so `auth` must ONLY ride on these ops — adding it to `ping`/`list`
/// would be rejected as a malformed request.
const AUTH_GATED_OPS: &[&str] = &["dispatch", "reply", "attach"];

/// Path to the claude daemon's control key, mirroring the CLI's own resolution
/// (`<config>/daemon/control.key`, where `<config>` is `$CLAUDE_CONFIG_DIR` or
/// `~/.claude`). Claude Code ≥2.1.168 generates this file (16 random bytes, hex,
/// mode 0600) and requires every gated op to echo it back.
fn control_key_path() -> Option<PathBuf> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".claude")))?;
    Some(base.join("daemon").join("control.key"))
}

/// Read the daemon control key, if present. Read fresh each call (the file is
/// tiny) so a key rotation across a daemon restart is picked up without needing
/// to restart cctui-daemon. Absence is not an error here: older claude builds
/// have no key file and don't gate, so callers send no `auth` and succeed.
pub fn control_key() -> Option<String> {
    let path = control_key_path()?;
    let key = std::fs::read_to_string(path).ok()?;
    let key = key.trim();
    if key.is_empty() { None } else { Some(key.to_owned()) }
}

/// Inject the control key as a top-level `auth` field when `request` is an
/// auth-gated op and doesn't already carry one. No-op otherwise.
fn inject_auth(request: &mut Value) {
    let is_gated =
        request.get("op").and_then(Value::as_str).is_some_and(|op| AUTH_GATED_OPS.contains(&op));
    if !is_gated || request.get("auth").is_some() {
        return;
    }
    if let (Some(obj), Some(key)) = (request.as_object_mut(), control_key()) {
        obj.insert("auth".to_owned(), Value::String(key));
    }
}

/// Upper bound on a request/response exchange. The claude daemon drops a
/// dispatch it deems stale without ever answering, so an unbounded
/// `read_line` here would hang the command forever.
pub const ONE_SHOT_TIMEOUT: Duration = Duration::from_secs(30);

/// Tests run the attach exchanges against fake workers whose own timing goes
/// through [`wait_ms`] too, so both sides shrink together.
const WAIT_DIVISOR: u64 = if cfg!(test) { 4 } else { 1 };

/// A wait in the attach exchanges with a worker's PTY.
const fn wait_ms(ms: u64) -> Duration {
    Duration::from_millis(ms / WAIT_DIVISOR)
}

/// Send a single request and read a single JSON-line response, failing after
/// [`ONE_SHOT_TIMEOUT`] if the daemon never answers.
pub async fn one_shot(socket: &Path, request: &Value) -> Result<Value> {
    one_shot_within(socket, request, ONE_SHOT_TIMEOUT).await
}

/// [`one_shot`] with an explicit bound on the whole exchange.
pub async fn one_shot_within(socket: &Path, request: &Value, bound: Duration) -> Result<Value> {
    let op = request.get("op").and_then(Value::as_str).unwrap_or("?").to_owned();
    let span = crate::adapter_runtime::child_span!(
        "claude.socket",
        "one_shot",
        otel.kind = "client",
        rpc.method = %op,
    );
    match tokio::time::timeout(bound, exchange(socket, request)).instrument(span).await {
        Ok(res) => res,
        Err(_) => bail!(
            "claude daemon did not answer `{op}` within {}s ({})",
            bound.as_secs(),
            socket.display()
        ),
    }
}

async fn exchange(socket: &Path, request: &Value) -> Result<Value> {
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connecting to {}", socket.display()))?;
    let (read_half, mut write_half) = stream.into_split();
    // Echo the daemon control key on auth-gated ops (dispatch/reply); a clone
    // keeps the borrow read-only for callers that reuse the request.
    let mut request = request.clone();
    inject_auth(&mut request);
    let mut line = serde_json::to_string(&request)?;
    line.push('\n');
    write_half.write_all(line.as_bytes()).await?;
    write_half.flush().await?;
    // Deliberately keep the write half open until the response is read. The
    // `dispatch` op drops the request as stale the moment it observes EOF on
    // the read side (`tengu_bg_dispatch_stale_drop`), so half-closing here —
    // as an earlier `drop(write_half)` did — silently killed every spawn.
    // Other ops don't care, so holding it open is universally safe.

    let mut reader = BufReader::new(read_half);
    let mut buf = String::new();
    let n = reader.read_line(&mut buf).await?;
    if n == 0 {
        bail!("daemon closed connection without response");
    }
    let resp: Value = serde_json::from_str(buf.trim())
        .with_context(|| format!("decoding response: {}", buf.trim()))?;
    Ok(resp)
}

/// Same as [`one_shot`] but deserialises directly into `T` and checks the
/// `ok: true` invariant. Returns an error if the daemon set `ok:false`.
pub async fn call<T: DeserializeOwned>(socket: &Path, request: &Value) -> Result<T> {
    let resp = one_shot(socket, request).await?;
    if resp.get("ok") == Some(&Value::Bool(false)) {
        let code = resp.get("code").and_then(Value::as_str).unwrap_or("?");
        let err = resp.get("error").and_then(Value::as_str).unwrap_or("?");
        bail!("daemon op failed: {code}: {err}");
    }
    Ok(serde_json::from_value(resp)?)
}

/// Interrupt the in-flight turn of a claude worker WITHOUT killing it.
/// The control socket has no turn-interrupt op, but the `attach`
/// op opens a live PTY mirror: after the attach ack the supervisor pipes any
/// raw bytes written on this connection straight into the worker's PTY as
/// keystrokes (`Y.on("data", o => L.write(i.write(o)))`). So we do exactly
/// what a human does to abort a turn — attach, send a bare ESC, then detach.
/// The worker, session, and transcript all stay live and resumable.
///
/// The lone ESC is held briefly before we drop the connection so claude's
/// input parser resolves it as the Escape key rather than waiting for the
/// continuation byte of an escape sequence (the classic terminal ESC-timeout).
pub async fn attach_interrupt(socket: &Path, short: &str) -> Result<()> {
    note_foreign_keys(short);
    // Raw ESC byte → PTY → the TUI aborts the in-flight turn.
    attach_send_keys(socket, short, b"\x1b").await
}

/// Answer a pending tool-permission prompt over the PTY. The control
/// socket's `permission-response` op is a no-op stub in current claude (it acks
/// `ok:true` but never resolves the prompt), so — exactly as the interrupt path
/// does for ESC — we attach and inject the keystroke a human would press:
/// `1`+Enter to approve (the highlighted "Yes" option), ESC to deny. Verified
/// against claude 2.1.161: approve runs the gated tool, deny skips it and the
/// worker returns to `tempo:"idle"`.
pub async fn attach_permission_response(socket: &Path, short: &str, allow: bool) -> Result<()> {
    note_foreign_keys(short);
    attach_send_keys(socket, short, permission_keys(allow)).await
}

const fn permission_keys(allow: bool) -> &'static [u8] {
    if allow { b"1\r" } else { b"\x1b" }
}

/// A menu (a permission prompt, a question) is open in the worker's terminal,
/// where an Enter would choose an option, so none was pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QuestionOpen {
    /// Nothing was typed yet: the message can be delivered again as it is.
    #[error("message not sent: a question is open in the terminal")]
    BeforeTyping,
    /// The text was typed but never submitted.
    #[error("message not sent: a question is open in the terminal")]
    BeforeEnter,
    /// It opened after an Enter that may have landed.
    #[error("message not confirmed as sent: a question is open in the terminal")]
    AfterEnter,
}

/// Somebody writes in the message that stands in the input line: an Enter
/// would send their half sentence along.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("somebody edits the message in the terminal")]
pub struct HandEdited;

fn written_in(screen: &str, first: Option<&str>, text: &str) -> bool {
    composer::held_draft(screen).is_some_and(|draft| composer::written_in(&draft, first, text))
}

/// How [`attach_submit`] decides an Enter actually submitted the draft.
#[derive(Debug, Clone)]
pub enum SubmitConfirm {
    /// Any PTY repaint within the confirm window. Only valid mid-turn, where
    /// the submit queues the message and the transcript won't grow until the
    /// turn picks it up; also the fallback when no transcript path is known.
    Repaint,
    /// A `"type":"user"` line appended to the transcript past `baseline`
    /// bytes — required for an idle worker: image-path ingestion repaints for
    /// seconds, so a swallowed Enter still "repaints" and the weaker check
    /// passes while the draft sits unsent.
    Transcript { path: PathBuf, baseline: u64 },
    /// The composer emptied, read off a fresh full-screen repaint. The only
    /// usable signal mid-turn: the submit merely queues the message, so the
    /// transcript stays put, and the spinner repaints regardless.
    Composer,
}

/// True once the transcript gained a complete line of one of `kinds` past
/// `baseline`. Reads only the appended region; partial trailing lines (a
/// write in flight) don't parse and simply don't match yet.
fn transcript_gained_entry(path: &Path, baseline: u64, kinds: &[&str]) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    if !file.metadata().is_ok_and(|m| m.len() > baseline) {
        return false;
    }
    if file.seek(SeekFrom::Start(baseline)).is_err() {
        return false;
    }
    let mut appended = String::new();
    if file.read_to_string(&mut appended).is_err() {
        return false;
    }
    appended.lines().any(|line| {
        serde_json::from_str::<Value>(line).ok().is_some_and(|v| {
            v.get("type").and_then(Value::as_str).is_some_and(|kind| kinds.contains(&kind))
        })
    })
}

/// Whether the transcript shows an idle worker took the reply with no Enter
/// pressed: a user or assistant line past the baseline. Only the transcript
/// signal counts.
#[must_use]
pub fn turn_entry_landed(confirm: &SubmitConfirm) -> bool {
    let SubmitConfirm::Transcript { path, baseline } = confirm else { return false };
    transcript_gained_entry(path, *baseline, &["user", "assistant"])
}

/// Whether the transcript already shows the submitted message.
fn user_line_landed(confirm: &SubmitConfirm) -> bool {
    let SubmitConfirm::Transcript { path, baseline } = confirm else { return false };
    transcript_gained_entry(path, *baseline, &["user"])
}

/// Before Enter number `attempt`: `true` when the message went in and a menu
/// opened after it, an error when a menu is up and nothing shows it went in.
fn landed_behind_menu(
    state: composer::ComposerState,
    confirm: &SubmitConfirm,
    attempt: u32,
) -> Result<bool> {
    if state != composer::ComposerState::Menu {
        return Ok(false);
    }
    if user_line_landed(confirm) {
        return Ok(true);
    }
    let open = if attempt == 1 { QuestionOpen::BeforeEnter } else { QuestionOpen::AfterEnter };
    Err(open.into())
}

/// Per worker: how many keystroke batches other than a reply's own (ESC,
/// form answers, permission keys) reached its PTY, and the start (epoch ms) of
/// the worker whose composer a reply left empty after the last of them.
#[derive(Debug, Default, Clone, Copy)]
struct ComposerKeys {
    epoch: u64,
    emptied: Option<i64>,
}

static COMPOSERS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, ComposerKeys>>> =
    std::sync::OnceLock::new();

fn composers() -> std::sync::MutexGuard<'static, HashMap<String, ComposerKeys>> {
    COMPOSERS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// An ESC can restore the last prompt into the composer as a draft.
fn note_foreign_keys(short: &str) {
    composers()
        .entry(short.to_owned())
        .and_modify(|k| *k = ComposerKeys { epoch: k.epoch + 1, emptied: None })
        .or_insert(ComposerKeys { epoch: 1, emptied: None });
}

/// Read before a reply is delivered, handed back to [`note_composer_emptied`].
#[must_use]
pub fn keys_epoch(short: &str) -> u64 {
    composers().get(short).map_or(0, |k| k.epoch)
}

/// A reply submitted into the worker of `short` that `started` then left its
/// composer empty, unless other keys reached it since `epoch` was read.
pub fn note_composer_emptied(short: &str, epoch: u64, started: Option<i64>) {
    composers()
        .entry(short.to_owned())
        .and_modify(|k| {
            if k.epoch == epoch {
                k.emptied = started;
            }
        })
        .or_insert_with(|| ComposerKeys { epoch: 0, emptied: started.filter(|_| epoch == 0) });
}

/// Whether the last reply left the composer of this very worker empty and no
/// other key of ours reached it since. Asking forgets it: a delivery that fails or
/// is dropped halfway leaves nothing known.
#[must_use]
pub fn take_known_empty(short: &str, started: Option<i64>) -> bool {
    let emptied = composers().get_mut(short).and_then(|k| k.emptied.take());
    emptied.is_some() && emptied == started
}

/// Submit the current draft in a worker PTY. Used after multiline `reply`
/// payloads: current Claude builds can accept the text into the composer but
/// leave it as an unsent draft, which is most visible for attachment messages
/// because the web UI appends staged file paths on separate lines.
///
/// The composer silently drops an Enter that arrives while it is still
/// ingesting the paste — image paths take seconds (claude reads the file and
/// swaps it for an `[Image #N]` placeholder), so no fixed delay is safe.
/// Wait for the screen to go quiet, press Enter, and re-press until `confirm`
/// proves it landed. An open menu gets no Enter: [`QuestionOpen`]. Nor does a
/// draft of `text` that somebody writes in: [`HandEdited`].
pub async fn attach_submit(
    socket: &Path,
    short: &str,
    text: &str,
    confirm: &SubmitConfirm,
) -> Result<()> {
    /// Window in which a submitted Enter must produce its confirm signal.
    const CONFIRM: Duration = wait_ms(1500);
    /// Poll cadence for the transcript while draining PTY bytes.
    const POLL: Duration = wait_ms(250);
    /// Enters that were followed by a repaint but no transcript growth: the
    /// keystroke probably landed and the transcript is lagging, so pressing
    /// again risks submitting a second (now empty or queued) message.
    const MAX_LANDED_ENTERS: u32 = 2;

    if matches!(confirm, SubmitConfirm::Composer) {
        return attach_submit_probed(socket, short, text).await;
    }

    let (attempts, confirm_window) = match confirm {
        SubmitConfirm::Repaint | SubmitConfirm::Composer => (3, CONFIRM),
        // Transcript growth lags the keypress (claude appends after the turn
        // starts), and each Enter swallowed mid-ingest burns an attempt: give
        // the strict mode more room.
        SubmitConfirm::Transcript { .. } => (6, wait_ms(4000)),
    };

    let (mut reader, mut write_half) = attach_handshake(socket, short).await?;
    let mut buf = vec![0_u8; READ_BUF];
    let mut landed_enters = 0_u32;
    let first = composer::strip_ansi(&settle(&mut reader, &mut buf).await?);
    let first_draft = composer::held_draft(&first);

    for attempt in 1..=attempts {
        let screen = if attempt == 1 { first.clone() } else { probe_screen(socket, short).await };
        if landed_behind_menu(composer::composer_state(&screen), confirm, attempt)? {
            return Ok(());
        }
        if attempt > 1 && written_in(&screen, first_draft.as_deref(), text) {
            return Err(HandEdited.into());
        }
        write_half.write_all(b"\r").await?;
        write_half.flush().await?;
        let deadline = tokio::time::Instant::now() + confirm_window;
        let mut repainted = false;
        let confirmed = loop {
            if user_line_landed(confirm) {
                break true;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break false;
            }
            // Drain PTY bytes while waiting: detects detach, and in Repaint
            // mode any output IS the confirmation.
            match tokio::time::timeout((deadline - now).min(POLL), reader.read(&mut buf)).await {
                Ok(Ok(0)) => bail!("worker detached during draft submit"),
                Ok(Ok(_)) if matches!(confirm, SubmitConfirm::Repaint) => break true,
                Ok(Ok(_)) => repainted = true,
                Err(_) => {}
                Ok(Err(err)) => return Err(err.into()),
            }
        };
        if confirmed {
            if attempt > 1 {
                tracing::info!(%short, attempt, "draft submit needed a retry Enter");
            }
            // Hold the connection so the keystroke is fully parsed before
            // detach fires the worker's attacher-close cleanup.
            tokio::time::sleep(wait_ms(200)).await;
            return Ok(());
        }
        if repainted {
            landed_enters += 1;
            if landed_enters >= MAX_LANDED_ENTERS {
                // A worker whose last status was stale is really mid-turn, where
                // a submit only queues: the transcript will never grow. An empty
                // composer proves the draft left anyway.
                if composer_emptied(socket, short).await {
                    return Ok(());
                }
                bail!(
                    "draft submit unconfirmed after {attempt} attempts; \
                     {landed_enters} Enters repainted without transcript growth, \
                     not retrying to avoid a double submit"
                );
            }
        }
    }
    if composer_emptied(socket, short).await {
        return Ok(());
    }
    bail!("draft submit Enter went unconfirmed after {attempts} attempts")
}

/// A message [`attach_submit`] typed and could not see taken.
pub struct Standing<'a> {
    pub text: &'a str,
    pub confirm: &'a SubmitConfirm,
    /// An Enter was pressed on it.
    pub pressed: bool,
    /// See [`HandEdited`]: no Enter any more, whoever wrote there sends it.
    pub edited: bool,
    pub stop: &'a CancellationToken,
    /// How long it may stand before somebody is told.
    pub slow_after: Duration,
}

/// Where a message that stood in the input line ended up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stood {
    Taken,
    /// It was never seen standing there, and nothing shows that it was taken.
    Unclear,
    /// It was typed but not submitted by cctui, or it stood, and now the screen does not show
    /// where it is. Typed again it could stand there twice.
    OutOfSight,
    /// Not taken: the worker is gone or the wait was called off.
    Lost,
}

/// Get a message that stands in the worker's input line taken, however long that needs: a loaded
/// machine can swallow every Enter for minutes. Enter is pressed at growing intervals, only on a
/// draft of the message that reads the same twice, never on a menu, and the text is never typed
/// again.
/// `say_slow` runs once when the message has stood for `slow_after`, with whether a menu is open.
pub async fn attach_submit_patiently<F>(
    socket: &Path,
    short: &str,
    message: &Standing<'_>,
    say_slow: impl FnOnce(bool) -> F + Send,
) -> Stood
where
    F: Future<Output = ()> + Send,
{
    const FIRST: Duration = wait_ms(2000);
    const LONGEST: Duration = wait_ms(60_000);
    const AFTER_ENTER: Duration = wait_ms(600);

    let started = tokio::time::Instant::now();
    let mut say_slow = Some(say_slow);
    let (mut pressed, mut stands) = (message.pressed, !message.pressed);
    let (mut seen, mut first): (Option<String>, Option<String>) = (None, None);
    let mut edited = message.edited;
    let (mut wait, mut blind) = (FIRST, 0_u32);
    loop {
        if user_line_landed(message.confirm) {
            return Stood::Taken;
        }
        let (state, draft, sent) = look(socket, short, seen.as_deref()).await;
        pressed |= sent;
        blind = if state == composer::ComposerState::Unknown { blind + 1 } else { 0 };
        match state {
            composer::ComposerState::Empty if pressed => return Stood::Taken,
            // The menu that was open swallowed it, or the Enter behind the answer to that menu
            // took it along, or a person did.
            composer::ComposerState::Empty => return Stood::OutOfSight,
            // A person's own text, or a hint of claude's: not ours to send.
            composer::ComposerState::Holding
                if !draft.as_deref().is_some_and(|d| composer::is_of(d, message.text)) =>
            {
                return if pressed { Stood::Unclear } else { Stood::OutOfSight };
            }
            composer::ComposerState::Holding => {
                stands = true;
                if sent {
                    tokio::time::sleep(AFTER_ENTER).await;
                    match look(socket, short, None).await.0 {
                        composer::ComposerState::Empty => return Stood::Taken,
                        after => stands = after == composer::ComposerState::Holding,
                    }
                }
                let known = first.is_some();
                if first.is_none() {
                    first.clone_from(&draft);
                }
                edited |= known
                    && draft
                        .as_deref()
                        .is_some_and(|d| composer::written_in(d, first.as_deref(), message.text));
                if seen.is_none() && !edited {
                    wait = FIRST;
                }
                seen = draft.filter(|_| !edited);
            }
            composer::ComposerState::Menu => {}
            composer::ComposerState::Unknown => {
                let gone = worker_gone(socket, short).await;
                if let Some(end) = unreadable(stands, gone, blind) {
                    return end;
                }
            }
        }
        let menu = state == composer::ComposerState::Menu;
        if (stands || menu)
            && started.elapsed() >= message.slow_after
            && let Some(say) = say_slow.take()
        {
            say(menu).await;
        }
        tokio::select! {
            () = message.stop.cancelled() => {
                return if stands { Stood::Lost } else { Stood::Unclear };
            }
            () = tokio::time::sleep(wait) => {}
        }
        wait = (wait * 2).min(LONGEST);
    }
}

/// What `blind` unreadable screens in a row end the wait with, if they do. Only a worker that is
/// `gone` proves a standing message lost: behind another view of the terminal it still stands.
const fn unreadable(stands: bool, gone: bool, blind: u32) -> Option<Stood> {
    /// About ten minutes for a message that stands.
    const MAX_BLIND: (u32, u32) = (3, 14);
    match (stands, gone) {
        (true, true) => Some(Stood::Lost),
        (true, false) if blind >= MAX_BLIND.1 => Some(Stood::OutOfSight),
        (false, true) => Some(Stood::Unclear),
        (false, false) if blind >= MAX_BLIND.0 => Some(Stood::Unclear),
        _ => None,
    }
}

/// The composer and its draft, with more time for the repaint than [`probe_composer`]: a message
/// only stands for long on a loaded machine. A draft that still reads like `again` gets an Enter
/// (`true`) on the same attach, so that no menu can open between the look and the key.
async fn look(
    socket: &Path,
    short: &str,
    again: Option<&str>,
) -> (composer::ComposerState, Option<String>, bool) {
    const WINDOW: Duration = wait_ms(1500);
    const TIMEOUT: Duration = wait_ms(8000);
    let attach = async {
        let (mut reader, keys) = attach_handshake(socket, short).await?;
        let frame = read_frame(&mut reader, WINDOW, WINDOW).await?;
        anyhow::Ok((reader, keys, composer::strip_ansi(&frame)))
    };
    let (_reader, mut keys, screen) = match tokio::time::timeout(TIMEOUT, attach).await {
        Ok(Ok(attached)) => attached,
        Ok(Err(err)) => {
            tracing::debug!(%err, %short, "probe of a standing message failed");
            return (composer::ComposerState::Unknown, None, false);
        }
        Err(_) => return (composer::ComposerState::Unknown, None, false),
    };
    let draft = composer::held_draft(&screen);
    let press = draft.is_some() && draft.as_deref() == again;
    if press && let Err(err) = write_paced(&mut keys, &[b"\r".to_vec()]).await {
        tracing::debug!(%err, %short, "Enter on a standing message failed");
    }
    (composer::composer_state(&screen), draft, press)
}

/// Whether a question or a permission prompt is on the screen; an unreadable one is looked at three
/// times.
pub async fn menu_is_open(socket: &Path, short: &str) -> bool {
    for _ in 0..3 {
        match look(socket, short, None).await.0 {
            composer::ComposerState::Unknown => {}
            state => return state == composer::ComposerState::Menu,
        }
    }
    false
}

/// Whether a prompt that was open is over. An unreadable screen does not say so.
pub async fn menu_is_over(socket: &Path, short: &str) -> bool {
    match look(socket, short, None).await.0 {
        composer::ComposerState::Empty | composer::ComposerState::Holding => true,
        composer::ComposerState::Menu => false,
        composer::ComposerState::Unknown => worker_gone(socket, short).await,
    }
}

/// Whether the claude daemon says that the worker has ended. No answer proves nothing.
async fn worker_gone(socket: &Path, short: &str) -> bool {
    let has = serde_json::json!({ "proto": 1, "op": "has", "short": short });
    one_shot(socket, &has)
        .await
        .is_ok_and(|resp| resp.get("alive").and_then(Value::as_bool) == Some(false))
}

/// Wait for a fresh attach to go quiet and return what it drew.
async fn settle(reader: &mut BufReader<OwnedReadHalf>, buf: &mut [u8]) -> Result<Vec<u8>> {
    /// PTY quiet period treated as "composer settled".
    const QUIET: Duration = wait_ms(600);
    /// Cap on the settle wait. Multi-image ingest can repaint well past 10s,
    /// so a swallowed Enter here is expected — the confirm loop retries it.
    const SETTLE_MAX: Duration = wait_ms(30_000);

    let start = tokio::time::Instant::now();
    let mut frame = Vec::new();
    loop {
        match tokio::time::timeout(QUIET, reader.read(buf)).await {
            Ok(Ok(0)) => bail!("worker detached before draft submit"),
            Ok(Ok(n)) => {
                frame.extend_from_slice(&buf[..n]);
                if start.elapsed() >= SETTLE_MAX {
                    return Ok(frame);
                }
            }
            Err(_) => return Ok(frame),
            Ok(Err(err)) => return Err(err.into()),
        }
    }
}

/// Whether a screen probe can prove the composer is now empty. Any failure or
/// unreadable frame answers `false`: the caller uses this to *stop* worrying, so
/// it must never guess a submit landed.
async fn composer_emptied(socket: &Path, short: &str) -> bool {
    matches!(probe_composer(socket, short).await, composer::ComposerState::Empty)
}

/// Read the composer off a fresh full-screen repaint. Unreadable, unattachable
/// or slow answers `Unknown` — callers must never press Enter on a guess.
async fn probe_composer(socket: &Path, short: &str) -> composer::ComposerState {
    composer::composer_state(&probe_screen(socket, short).await)
}

/// The text of the menu `short` shows, `None` for any other screen.
pub(super) async fn menu_on_screen(socket: &Path, short: &str) -> Option<String> {
    composer::menu_text(&probe_screen(socket, short).await)
}

/// Like [`menu_on_screen`], but `None` where no picture came in time.
pub(super) async fn menu_in_picture(socket: &Path, short: &str) -> Option<Option<String>> {
    let screen = probe_screen(socket, short).await;
    (!screen.trim().is_empty()).then(|| composer::menu_text(&screen))
}

/// Like [`menu_on_screen`], but `None` where the screen shows neither a menu nor an input line.
pub(super) async fn menu_seen(socket: &Path, short: &str) -> Option<Option<String>> {
    let screen = probe_screen(socket, short).await;
    match composer::composer_state(&screen) {
        composer::ComposerState::Unknown => None,
        composer::ComposerState::Menu => Some(composer::menu_text(&screen)),
        composer::ComposerState::Empty | composer::ComposerState::Holding => Some(None),
    }
}

/// A fresh full-screen repaint, empty when it cannot be had in time.
async fn probe_screen(socket: &Path, short: &str) -> String {
    /// How long the probe collects bytes for its frame.
    const WINDOW: Duration = wait_ms(700);
    /// Bound on the whole probe — an unattachable worker must not hang a submit.
    const TIMEOUT: Duration = wait_ms(3000);

    read_screen(socket, short, WINDOW, WINDOW, TIMEOUT).await
}

/// Read the composer off a fresh repaint, returning once the repaint has gone
/// quiet. Only fit for an idle worker, whose screen stops changing after the
/// repaint; a busy one repaints its spinner and simply runs to the window.
///
/// With `at_once` a whole picture of an empty composer ends the look; anything
/// else on it is looked at until it is quiet.
async fn probe_composer_settled(
    socket: &Path,
    short: &str,
    at_once: bool,
) -> (composer::ComposerState, bool) {
    const WINDOW: Duration = wait_ms(700);
    const QUIET: Duration = wait_ms(250);
    const TIMEOUT: Duration = wait_ms(3000);

    let empty = |frame: &[u8]| {
        at_once
            && composer::is_whole_picture(frame)
            && composer::composer_state(&composer::strip_ansi(frame))
                == composer::ComposerState::Empty
    };
    let look = async {
        let (mut reader, _write_half) = attach_handshake(socket, short).await?;
        let frame = read_frame_until(&mut reader, WINDOW, QUIET, empty).await?;
        anyhow::Ok((composer::composer_state(&composer::strip_ansi(&frame)), empty(&frame)))
    };
    match tokio::time::timeout(TIMEOUT, look).await {
        Ok(Ok(seen)) => seen,
        Ok(Err(err)) => {
            tracing::debug!(%err, %short, "composer probe failed");
            (composer::ComposerState::Unknown, false)
        }
        Err(_) => (composer::ComposerState::Unknown, false),
    }
}

async fn read_screen(
    socket: &Path,
    short: &str,
    window: Duration,
    quiet: Duration,
    bound: Duration,
) -> String {
    match tokio::time::timeout(bound, attach_screen(socket, short, window, quiet)).await {
        Ok(Ok(screen)) => screen,
        Ok(Err(err)) => {
            tracing::debug!(%err, %short, "composer probe failed");
            String::new()
        }
        Err(_) => String::new(),
    }
}

/// Read one full screen frame from a worker.
///
/// A fresh attach makes the worker repaint everything, so the bytes coalesced
/// within `window`, or until `quiet` passes with no new byte after the first,
/// are the current screen. Never writes after the request — the bytes would
/// land as keystrokes.
async fn attach_screen(
    socket: &Path,
    short: &str,
    window: Duration,
    quiet: Duration,
) -> Result<String> {
    let (mut reader, _write_half) = attach_handshake(socket, short).await?;
    let frame = read_frame(&mut reader, window, quiet).await?;
    Ok(composer::strip_ansi(&frame))
}

/// The raw repaint a fresh attach produces: bytes coalesced within `window`,
/// or until `quiet` passes with no new byte after the first.
async fn read_frame(
    reader: &mut BufReader<OwnedReadHalf>,
    window: Duration,
    quiet: Duration,
) -> Result<Vec<u8>> {
    read_frame_until(reader, window, quiet, |_| false).await
}

/// [`read_frame`], over as soon as `enough` says so of the bytes so far.
async fn read_frame_until(
    reader: &mut BufReader<OwnedReadHalf>,
    window: Duration,
    quiet: Duration,
    enough: impl Fn(&[u8]) -> bool,
) -> Result<Vec<u8>> {
    let mut frame: Vec<u8> = Vec::new();
    let mut buf = vec![0_u8; READ_BUF];
    let deadline = tokio::time::Instant::now() + window;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let wait = if frame.is_empty() { deadline - now } else { (deadline - now).min(quiet) };
        match tokio::time::timeout(wait, reader.read(&mut buf)).await {
            Ok(Ok(0)) => bail!("worker detached during screen probe"),
            Ok(Ok(n)) => {
                frame.extend_from_slice(&buf[..n]);
                if enough(&frame) {
                    break;
                }
            }
            Ok(Err(err)) => return Err(err.into()),
            Err(_) => break,
        }
    }
    Ok(frame)
}

/// The permission dialog on a fresh repaint, over as soon as one picture is whole.
async fn read_ask(reader: &mut BufReader<OwnedReadHalf>) -> Result<ask_dialog::Screen> {
    const WINDOW: Duration = wait_ms(1500);
    let frame =
        read_frame_until(reader, WINDOW, WINDOW, |f| ask_dialog::picture(f).is_some()).await?;
    Ok(ask_dialog::read(&frame))
}

const ASK_BOUND: Duration = wait_ms(5000);

pub(super) async fn ask_on_screen(socket: &Path, short: &str) -> ask_dialog::Screen {
    let look = async { read_ask(&mut attach_handshake(socket, short).await?.0).await };
    match tokio::time::timeout(ASK_BOUND, look).await {
        Ok(Ok(screen)) => screen,
        Ok(Err(err)) => {
            tracing::debug!(%err, %short, "look for a permission dialog failed");
            ask_dialog::Screen::Unreadable
        }
        Err(_) => ask_dialog::Screen::Unreadable,
    }
}

/// Answer the permission dialog of `short` if it still asks what `asked` does. The look and the
/// keys share one attach, so nothing can come up between them. `false`: no key was sent.
pub(super) async fn answer_ask_dialog(
    socket: &Path,
    short: &str,
    asked: &ask_dialog::Dialog,
    allow: bool,
) -> Result<bool> {
    let answer = async {
        let (mut reader, mut write_half) = attach_handshake(socket, short).await?;
        match read_ask(&mut reader).await? {
            ask_dialog::Screen::Dialog(open) if open.asks_the_same(asked) => {}
            _ => return Ok(false),
        }
        note_foreign_keys(short);
        write_paced(&mut write_half, &[permission_keys(allow).to_vec()]).await?;
        Ok(true)
    };
    tokio::time::timeout(ASK_BOUND, answer)
        .await
        .map_err(|_| anyhow::anyhow!("the look at the permission dialog timed out"))?
}

/// What a fresh repaint showed when a folder-trust answer probed the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustScreen {
    /// Claude Code's startup folder-trust dialog is the last thing drawn; with
    /// `accept`, its accept keys were sent on the same attach.
    Dialog,
    /// Anything else: no key was sent.
    Other,
}

/// Probe the screen for Claude Code's folder-trust dialog, and with `accept`
/// press its accept option on the same attach, so nothing the worker draws
/// can slip in between the check and the keys. Keys only ever go to a screen
/// whose last drawn text is that dialog, asking for what the user agreed to.
pub(super) async fn attach_trust_dialog(
    socket: &Path,
    short: &str,
    accept: Option<super::trust_prompt::Scope>,
) -> Result<TrustScreen> {
    const WINDOW: Duration = wait_ms(1500);
    const QUIET: Duration = wait_ms(300);
    const BOUND: Duration = wait_ms(5000);

    tokio::time::timeout(BOUND, async {
        let (mut reader, mut write_half) = attach_handshake(socket, short).await?;
        let frame = read_frame(&mut reader, WINDOW, QUIET).await?;
        let Some((scope, keys)) = super::trust_prompt::dialog_on_screen(&frame) else {
            return Ok(TrustScreen::Other);
        };
        if let Some(agreed) = accept {
            if scope != agreed {
                return Ok(TrustScreen::Other);
            }
            note_foreign_keys(short);
            let chunks: Vec<Vec<u8>> = keys.iter().map(|k| k.to_vec()).collect();
            write_paced(&mut write_half, &chunks).await?;
        }
        Ok(TrustScreen::Dialog)
    })
    .await
    .map_err(|_| anyhow::anyhow!("folder-trust screen probe timed out"))?
}

/// Submit a draft in a worker that is mid-turn. The quiet-screen heuristic
/// [`attach_submit`] uses is unusable here — a busy claude repaints its spinner
/// several times a second, so the screen never goes quiet and every Enter is
/// followed by bytes that look like a confirmation. Instead: give the composer a
/// short ingest grace, press Enter, and read the composer back off a fresh
/// full-screen repaint. Re-press only while the draft is provably still there,
/// which is the one state where another Enter cannot double-submit. A menu on
/// the screen gets no Enter at all, not even the first.
async fn attach_submit_probed(socket: &Path, short: &str, text: &str) -> Result<()> {
    /// Grace for the composer to finish ingesting the paste (image paths are
    /// read and swapped for `[Image #N]`) before the first Enter.
    const INGEST_GRACE: Duration = wait_ms(1200);
    /// Settling time between an Enter and the probe that judges it.
    const AFTER_ENTER: Duration = wait_ms(600);
    const MAX_ATTEMPTS: u32 = 6;
    /// Consecutive unreadable frames after which we stop pressing: a landed
    /// submit must never be doubled just because the screen got unclear.
    const MAX_UNKNOWN: u32 = 2;

    let (mut reader, mut write_half) = attach_handshake(socket, short).await?;
    let mut buf = vec![0_u8; READ_BUF];
    // Draining is not optional: an unread attach backs up the worker's PTY
    // writer.
    let frame = drain_for(&mut reader, &mut buf, INGEST_GRACE).await?;
    let first = composer::strip_ansi(&frame);
    if composer::composer_state(&first) == composer::ComposerState::Menu {
        return Err(QuestionOpen::BeforeEnter.into());
    }
    let first_draft = composer::held_draft(&first);

    let mut unknown = 0_u32;
    for attempt in 1..=MAX_ATTEMPTS {
        write_half.write_all(b"\r").await?;
        write_half.flush().await?;
        drain_for(&mut reader, &mut buf, AFTER_ENTER).await?;

        let screen = probe_screen(socket, short).await;
        let state = composer::composer_state(&screen);
        if matches!(state, composer::ComposerState::Unknown) {
            unknown += 1;
        } else {
            unknown = 0;
        }
        match composer::next_submit_step(state, attempt, unknown, MAX_ATTEMPTS, MAX_UNKNOWN) {
            composer::SubmitStep::Done => {
                if attempt > 1 {
                    tracing::info!(%short, attempt, "queued draft submit needed retry Enters");
                }
                tokio::time::sleep(wait_ms(200)).await;
                return Ok(());
            }
            composer::SubmitStep::Press if written_in(&screen, first_draft.as_deref(), text) => {
                return Err(HandEdited.into());
            }
            composer::SubmitStep::Press => {}
            composer::SubmitStep::GiveUp if state == composer::ComposerState::Menu => {
                return Err(QuestionOpen::AfterEnter.into());
            }
            composer::SubmitStep::GiveUp => bail!(
                "queued draft still in the composer after {attempt} Enters (last probe: {state:?})"
            ),
        }
    }
    bail!("queued draft submit went unconfirmed after {MAX_ATTEMPTS} Enters")
}

/// Read PTY bytes for `window`, failing if the worker detaches.
async fn drain_for(
    reader: &mut BufReader<OwnedReadHalf>,
    buf: &mut [u8],
    window: Duration,
) -> Result<Vec<u8>> {
    let deadline = tokio::time::Instant::now() + window;
    let mut drawn = Vec::new();
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(drawn);
        }
        match tokio::time::timeout(deadline - now, reader.read(buf)).await {
            Ok(Ok(0)) => bail!("worker detached during draft submit"),
            Ok(Ok(n)) => drawn.extend_from_slice(&buf[..n]),
            Ok(Err(err)) => return Err(err.into()),
            Err(_) => return Ok(drawn),
        }
    }
}

/// Answer a pending `AskUserQuestion` form natively: inject the
/// keystroke sequence a human would press, one chunk per UI step, paced so the
/// form's renderer keeps up between steps. The grammar (verified live against
/// claude 2.1.162):
///   - single-select question: the option digit selects AND auto-advances
///   - multiSelect question: digits toggle each option, Tab advances
///   - multi-question forms and any multiSelect end on a "Review your answers"
///     screen whose first option is "Submit answers" → a final `1` submits;
///     a lone single-select question submits straight from the digit.
///
/// Claude then records a genuine `tool_result` with the selected labels — no
/// "User declined to answer questions", no extra user turn.
pub async fn attach_answer_keys(socket: &Path, short: &str, chunks: &[Vec<u8>]) -> Result<()> {
    note_foreign_keys(short);
    attach_send_chunks(socket, short, chunks).await
}

/// Lines of restored draft `attach_clear_composer` can remove: an ESC-ESC
/// restore of an attachment message is the user text plus the
/// `Attached file(s):` block, so a handful of lines covers the common case.
pub const CLEAR_COMPOSER_LINES: usize = 4;

/// Empty the worker's TUI composer before a `reply` types into it. ESC ESC in
/// the terminal restores the previous prompt as a draft, and the `reply` op
/// appends to whatever is there. Each Ctrl+U (kill to line start) plus
/// Backspace (join onto the previous line) eats one line of a multiline
/// draft; both keys are no-ops on an empty composer. Sent as one write: the
/// composer's key parser splits the burst (verified against claude 2.1.318),
/// unlike the form renderer [`attach_answer_keys`] paces for. Never a bare
/// ESC: idle ESC is exactly what restores the draft, and mid-turn it aborts
/// the turn.
pub async fn attach_clear_composer(socket: &Path, short: &str) -> Result<()> {
    attach_send_keys(socket, short, &b"\x15\x7f".repeat(CLEAR_COMPOSER_LINES)).await
}

/// What the pre-reply clear did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerClear {
    /// The first whole picture showed an empty composer, so no key was sent.
    SeenAtOnce,
    /// A screen probe read an empty composer, so no key was sent.
    Skipped,
    /// The clear ran: the probe saw a draft or could not read the screen.
    Cleared,
    /// What stands there stays: the message goes past it.
    Kept,
}

impl ComposerClear {
    /// Stable label for logs and spans.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SeenAtOnce => "empty_at_once",
            Self::Skipped => "skipped_empty_screen",
            Self::Cleared => "cleared",
            Self::Kept => "kept",
        }
    }
}

/// Empty the composer before a `reply` unless one screen probe shows it empty.
///
/// A draft or an unreadable screen gets the full [`attach_clear_composer`]; an
/// open menu gets no key and is an error, as the reply would choose an option.
/// `at_once`: see [`probe_composer_settled`]. With `keep` nothing is cleared.
pub async fn attach_clear_composer_unless_empty(
    socket: &Path,
    short: &str,
    at_once: bool,
    keep: bool,
) -> Result<ComposerClear> {
    match probe_composer_settled(socket, short, at_once).await {
        (composer::ComposerState::Empty, true) => Ok(ComposerClear::SeenAtOnce),
        (composer::ComposerState::Empty, false) => Ok(ComposerClear::Skipped),
        (composer::ComposerState::Menu, _) => Err(QuestionOpen::BeforeTyping.into()),
        (composer::ComposerState::Holding | composer::ComposerState::Unknown, _) if keep => {
            Ok(ComposerClear::Kept)
        }
        (composer::ComposerState::Holding | composer::ComposerState::Unknown, _) => {
            attach_clear_composer(socket, short).await?;
            Ok(ComposerClear::Cleared)
        }
    }
}

/// Attach to a worker's PTY mirror, inject `keys` as raw keystroke bytes, hold
/// briefly so the worker's input parser settles (notably so a lone ESC resolves
/// as Escape rather than the lead-in of an escape sequence), then detach. The
/// attach ack is read first so we never fire keys at a dead/unattachable worker.
async fn attach_send_keys(socket: &Path, short: &str, keys: &[u8]) -> Result<()> {
    attach_send_chunks(socket, short, std::slice::from_ref(&keys.to_vec())).await
}

/// Send `request` and read the one-line ack, empty when the peer closed first.
/// The returned reader holds whatever PTY bytes came right behind the ack.
pub(super) async fn send_attach(
    stream: UnixStream,
    request: &Value,
) -> Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf, String)> {
    let (read_half, mut write_half) = stream.into_split();
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    write_half.write_all(line.as_bytes()).await?;
    write_half.flush().await?;
    let mut reader = BufReader::new(read_half);
    let mut ack = String::new();
    reader.read_line(&mut ack).await?;
    Ok((reader, write_half, ack))
}

/// Open an `attach` connection and read the ack. Post-ack the read half
/// streams raw PTY bytes and anything written is injected as keystrokes.
async fn attach_handshake(
    socket: &Path,
    short: &str,
) -> Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf)> {
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connecting to {}", socket.display()))?;
    let mut attach_req =
        serde_json::json!({"proto":1,"op":"attach","short":short,"cols":120,"rows":40});
    inject_auth(&mut attach_req);
    let (reader, write_half, ack) = send_attach(stream, &attach_req).await?;
    if ack.is_empty() {
        bail!("daemon closed connection before attach ack");
    }
    let ack: Value = serde_json::from_str(ack.trim())
        .with_context(|| format!("decoding attach ack: {}", ack.trim()))?;
    if ack.get("ok") == Some(&Value::Bool(false)) {
        let code = ack.get("code").and_then(Value::as_str).unwrap_or("?");
        let err = ack.get("error").and_then(Value::as_str).unwrap_or("?");
        bail!("attach failed: {code}: {err}");
    }
    Ok((reader, write_half))
}

/// Shared attach-and-type core: one PTY attach, then each chunk of `chunks`
/// written 350ms apart so the TUI processes every step (a digit that selects,
/// a Tab that switches question, the submit confirm) before the next arrives.
/// The trailing hold doubles as the ESC-disambiguation delay `attach_send_keys`
/// has always needed.
async fn attach_send_chunks(socket: &Path, short: &str, chunks: &[Vec<u8>]) -> Result<()> {
    let (_reader, mut write_half) = attach_handshake(socket, short).await?;
    write_paced(&mut write_half, chunks).await
}

async fn write_paced(write_half: &mut OwnedWriteHalf, chunks: &[Vec<u8>]) -> Result<()> {
    for (i, keys) in chunks.iter().enumerate() {
        if i > 0 {
            // Pace successive steps so the form renderer keeps up (verified
            // stable at 350ms against claude 2.1.162; digits/Tab dropped when
            // fired back-to-back).
            tokio::time::sleep(wait_ms(350)).await;
        }
        write_half.write_all(keys).await?;
        write_half.flush().await?;
    }
    // Hold the connection so the keystroke is parsed before detach (dropping
    // the stream fires the worker's attacher-close cleanup).
    tokio::time::sleep(wait_ms(200)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_socket(tag: &str) -> PathBuf {
        crate::scratch::scratch(&format!("cctui-sock-{tag}")).join("d.sock")
    }

    #[tokio::test]
    async fn one_shot_fails_within_bound_when_daemon_never_answers() {
        let path = scratch_socket("silent");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let hold = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(stream);
        });
        let started = std::time::Instant::now();
        let err = one_shot_within(
            &path,
            &serde_json::json!({"proto": 1, "op": "dispatch"}),
            Duration::from_millis(200),
        )
        .await
        .expect_err("a silent daemon must not hang the call");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(err.to_string().contains("did not answer `dispatch`"), "{err}");
        hold.abort();
    }

    #[tokio::test]
    async fn one_shot_returns_the_reply_when_the_daemon_answers() {
        let path = scratch_socket("reply");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (r, mut w) = stream.into_split();
            let mut line = String::new();
            BufReader::new(r).read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(req.get("op").and_then(Value::as_str), Some("ping"));
            w.write_all(b"{\"ok\":true,\"op\":\"ping\"}\n").await.unwrap();
        });
        let resp =
            one_shot_within(&path, &serde_json::json!({"op": "ping"}), Duration::from_secs(5))
                .await
                .unwrap();
        assert_eq!(resp.get("ok"), Some(&Value::Bool(true)));
    }

    /// End-to-end check against a *live* `claude daemon` control socket:
    /// proves the half-open fix (we must NOT close the write half) and that
    /// `call` surfaces `ok:false`. Spawns a real `fleet` session via the same
    /// payload shape `Driver::prepare_spawn` builds, then kills it. Ignored by
    /// default — run with a daemon present:
    ///   `cargo test -p cctui-daemon live_dispatch_roundtrip -- --ignored`
    #[tokio::test]
    #[ignore = "requires a live `claude daemon` control socket"]
    async fn live_dispatch_roundtrip() {
        let sock = super::super::discovery::Discovery::for_current_user()
            .locate()
            .expect("no live claude daemon socket — start `claude` first");

        let session_id = uuid::Uuid::new_v4().to_string();
        let short = &session_id[..8];
        let nonce = super::super::launch::nonce();
        let cwd = std::env::current_dir().unwrap().to_string_lossy().into_owned();
        let req = serde_json::json!({
            "proto": 1, "op": "dispatch", "timeoutMs": 15000,
            "d": {
                "proto": 1, "short": short, "nonce": nonce, "sessionId": session_id,
                "createdAt": 0u64, "source": "fleet", "cwd": cwd,
                "launch": {"mode": "prompt", "args": [
                    "--session-id", session_id, "--agent", "claude", "--", "wait quietly"
                ]},
                "env": {}, "isolation": "none", "respawnFlags": ["--agent", "claude"],
                "agent": "claude", "seed": {"intent": "socket roundtrip test"},
                "cols": 120, "rows": 40,
            }
        });

        let resp: Value = call(&sock, &req).await.expect("dispatch should be accepted");
        assert_eq!(resp.get("op").and_then(Value::as_str), Some("dispatch"));

        // Clean up the session we just spawned.
        let _ = one_shot(
            &sock,
            &serde_json::json!({
                "proto": 1, "op": "kill", "short": short, "signal": "SIGTERM"
            }),
        )
        .await;
    }

    /// Proves seeding `name`/`nameSource` makes the daemon write the
    /// display name into `~/.claude/jobs/<short>/state.json`. Run with a live
    /// daemon: `cargo test -p cctui-daemon live_dispatch_seeds_name -- --ignored`.
    #[tokio::test]
    #[ignore = "requires a live `claude daemon` control socket"]
    async fn live_dispatch_seeds_name() {
        let sock = super::super::discovery::Discovery::for_current_user()
            .locate()
            .expect("no live claude daemon socket — start `claude` first");

        let session_id = uuid::Uuid::new_v4().to_string();
        let short = &session_id[..8];
        let nonce = super::super::launch::nonce();
        let cwd = std::env::current_dir().unwrap().to_string_lossy().into_owned();
        let want_name = "cct-135 seed name probe";
        let req = serde_json::json!({
            "proto": 1, "op": "dispatch", "timeoutMs": 15000,
            "d": {
                "proto": 1, "short": short, "nonce": nonce, "sessionId": session_id,
                "createdAt": 0u64, "source": "fleet", "cwd": cwd,
                "launch": {"mode": "prompt", "args": [
                    "--session-id", session_id, "--agent", "claude",
                    "--name", want_name, "--", "wait quietly"
                ]},
                "env": {}, "isolation": "none", "respawnFlags": ["--agent", "claude"],
                "agent": "claude",
                "seed": {"intent": "", "name": want_name, "nameSource": "user"},
                "cols": 120, "rows": 40,
            }
        });
        let resp: Value = call(&sock, &req).await.expect("dispatch should be accepted");
        assert_eq!(resp.get("op").and_then(Value::as_str), Some("dispatch"));

        // The daemon writes state.json asynchronously; poll briefly.
        let jobs_root = super::super::state::default_jobs_root();
        let mut got = None;
        for _ in 0..40 {
            if let Some(s) = super::super::state::StateJson::read(&jobs_root, short)
                && s.name.is_some()
            {
                got = s.name;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        let _ = one_shot(
            &sock,
            &serde_json::json!({
                "proto": 1, "op": "kill", "short": short, "signal": "SIGTERM"
            }),
        )
        .await;

        assert_eq!(got.as_deref(), Some(want_name), "seeded name should land in state.json");
    }

    /// Fake worker whose composer is still ingesting a pasted image when the
    /// first Enter arrives (it streams bytes past the quiet window, then
    /// swallows that Enter without repainting): `attach_submit` must wait out
    /// the ingest, detect the missing repaint, and land a retry Enter.
    #[tokio::test]
    async fn attach_submit_retries_swallowed_enter() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);

            let mut req = String::new();
            reader.read_line(&mut req).await.unwrap();
            let req: Value = serde_json::from_str(req.trim()).unwrap();
            assert_eq!(req.get("op").and_then(Value::as_str), Some("attach"));
            write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();

            for _ in 0..3 {
                write_half.write_all(b"ingesting image...").await.unwrap();
                write_half.flush().await.unwrap();
                tokio::time::sleep(wait_ms(200)).await;
            }

            let mut key = [0_u8; 1];
            reader.read_exact(&mut key).await.unwrap();
            assert_eq!(key[0], b'\r', "first submit keystroke");

            reader.read_exact(&mut key).await.unwrap();
            assert_eq!(key[0], b'\r', "retry keystroke after no repaint");
            write_half.write_all(b"composer cleared, turn started").await.unwrap();
            write_half.flush().await.unwrap();
            tokio::time::sleep(wait_ms(400)).await;
        });

        attach_submit(&sock, "aaaaaaaa", "", &SubmitConfirm::Repaint)
            .await
            .expect("submit should succeed via retry");
        server.await.unwrap();
    }

    /// Transcript mode must NOT trust repaints: the fake worker keeps
    /// streaming ingest output after the first Enter (the exact false-confirm
    /// of the image-upload bug) and only appends the user entry to the
    /// transcript after the second Enter — success requires that retry.
    #[tokio::test]
    async fn attach_submit_transcript_ignores_repaint_noise() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{\"type\":\"assistant\"}\n").unwrap();
        let baseline = std::fs::metadata(&transcript).unwrap().len();
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let transcript_srv = transcript.clone();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);

            let mut req = String::new();
            reader.read_line(&mut req).await.unwrap();
            write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();

            let mut key = [0_u8; 1];
            reader.read_exact(&mut key).await.unwrap();
            assert_eq!(key[0], b'\r', "first submit keystroke");
            for _ in 0..4 {
                write_half.write_all(b"still ingesting [Image #2]...").await.unwrap();
                write_half.flush().await.unwrap();
                tokio::time::sleep(wait_ms(300)).await;
            }

            reader.read_exact(&mut key).await.unwrap();
            assert_eq!(key[0], b'\r', "retry despite repaint noise");
            let mut f = std::fs::OpenOptions::new().append(true).open(&transcript_srv).unwrap();
            std::io::Write::write_all(&mut f, b"{\"type\":\"user\"}\n").unwrap();
            tokio::time::sleep(wait_ms(600)).await;
        });

        attach_submit(
            &sock,
            "aaaaaaaa",
            "",
            &SubmitConfirm::Transcript { path: transcript, baseline },
        )
        .await
        .expect("submit should confirm via transcript growth");
        server.await.unwrap();
    }

    #[test]
    fn turn_entry_landed_reads_only_turn_lines_past_the_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{\"type\":\"user\"}\n").unwrap();
        let baseline = std::fs::metadata(&transcript).unwrap().len();
        let confirm = SubmitConfirm::Transcript { path: transcript.clone(), baseline };
        assert!(!turn_entry_landed(&confirm), "the baseline's own user line");
        let mut f = std::fs::OpenOptions::new().append(true).open(&transcript).unwrap();
        std::io::Write::write_all(&mut f, b"{\"type\":\"system\"}\n{\"type\":\"user\"").unwrap();
        assert!(!turn_entry_landed(&confirm), "metadata and a partial line");
        std::io::Write::write_all(&mut f, b"}\n").unwrap();
        assert!(turn_entry_landed(&confirm));
        let assistant_only = dir.path().join("assistant.jsonl");
        std::fs::write(&assistant_only, "{\"type\":\"assistant\"}\n").unwrap();
        assert!(turn_entry_landed(&SubmitConfirm::Transcript {
            path: assistant_only,
            baseline: 0
        }));
        assert!(!turn_entry_landed(&SubmitConfirm::Repaint));
        assert!(!turn_entry_landed(&SubmitConfirm::Composer));
    }

    #[tokio::test]
    async fn only_a_reply_with_no_esc_since_leaves_the_composer_known_empty() {
        const LIFE: Option<i64> = Some(7);
        let short = format!("k-{}", uuid::Uuid::new_v4());
        assert!(!take_known_empty(&short, LIFE), "unknown until a reply empties it");
        note_composer_emptied(&short, keys_epoch(&short), LIFE);
        assert!(take_known_empty(&short, LIFE));
        assert!(!take_known_empty(&short, LIFE), "asking forgets it");
        note_composer_emptied(&short, keys_epoch(&short), LIFE);
        assert!(!take_known_empty(&short, Some(8)), "another worker under the same name");
        note_composer_emptied(&short, keys_epoch(&short), None);
        assert!(!take_known_empty(&short, None), "a worker of unknown start");

        note_composer_emptied(&short, keys_epoch(&short), LIFE);
        let epoch = keys_epoch(&short);
        let sock = scratch_socket("nobody");
        assert!(attach_interrupt(&sock, &short).await.is_err());
        assert!(!take_known_empty(&short, LIFE), "an ESC that may have landed restores drafts");
        note_composer_emptied(&short, epoch, LIFE);
        assert!(!take_known_empty(&short, LIFE), "an ESC during the reply wins");
        note_composer_emptied(&short, keys_epoch(&short), LIFE);
        assert!(take_known_empty(&short, LIFE));

        let _ = attach_permission_response(&sock, &short, false).await;
        assert!(!take_known_empty(&short, LIFE));
        note_composer_emptied(&short, keys_epoch(&short), LIFE);
        let _ = attach_answer_keys(&sock, &short, &[b"1".to_vec()]).await;
        assert!(!take_known_empty(&short, LIFE));
        let other = format!("k-{}", uuid::Uuid::new_v4());
        assert!(!take_known_empty(&other, LIFE), "per worker");
    }

    /// The pre-reply clear is exactly `CLEAR_COMPOSER_LINES` Ctrl+U+Backspace
    /// steps in one burst and nothing else: no ESC (idle ESC restores the
    /// draft we are trying to remove), no Enter, no pacing.
    #[tokio::test]
    async fn attach_clear_composer_sends_kill_line_steps_in_one_burst() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut req = String::new();
            reader.read_line(&mut req).await.unwrap();
            let req: Value = serde_json::from_str(req.trim()).unwrap();
            assert_eq!(req.get("op").and_then(Value::as_str), Some("attach"));
            write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();

            let mut first = [0_u8; 1];
            reader.read_exact(&mut first).await.unwrap();
            let mut keys = first.to_vec();
            let mut rest = vec![0_u8; 2 * CLEAR_COMPOSER_LINES - 1];
            tokio::time::timeout(Duration::from_millis(100), reader.read_exact(&mut rest))
                .await
                .expect("the clear must arrive as one burst, not paced steps")
                .unwrap();
            keys.extend_from_slice(&rest);
            assert_eq!(keys, b"\x15\x7f".repeat(CLEAR_COMPOSER_LINES));
            let mut trailing = Vec::new();
            reader.read_to_end(&mut trailing).await.unwrap();
            assert!(trailing.is_empty(), "unexpected trailing keys: {trailing:?}");
        });

        let started = tokio::time::Instant::now();
        attach_clear_composer(&sock, "aaaaaaaa").await.expect("clear should succeed");
        let took = started.elapsed();
        server.await.unwrap();
        assert!(took < Duration::from_millis(500), "the clear must not pace, took {took:?}");
    }

    type Counter = std::sync::Arc<std::sync::atomic::AtomicU32>;
    type Typed = std::sync::Arc<std::sync::Mutex<Vec<u8>>>;

    /// Fake idle worker: every attach repaints `frame`, then every keystroke
    /// is recorded. Returns the attach count and the keys typed.
    fn spawn_idle_worker(
        listener: tokio::net::UnixListener,
        frame: &'static str,
    ) -> (tokio::task::JoinHandle<()>, Counter, Typed) {
        let attaches = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let typed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let attach_count = std::sync::Arc::clone(&attaches);
        let keys_seen = std::sync::Arc::clone(&typed);
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let attach_count = std::sync::Arc::clone(&attach_count);
                let keys_seen = std::sync::Arc::clone(&keys_seen);
                // A submit keeps its attach while it probes the screen on another one.
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut req = String::new();
                    if reader.read_line(&mut req).await.unwrap_or(0) == 0 {
                        return;
                    }
                    attach_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();
                    write_half.write_all(frame.as_bytes()).await.unwrap();
                    let mut rest = Vec::new();
                    reader.read_to_end(&mut rest).await.unwrap();
                    keys_seen.lock().unwrap().extend_from_slice(&rest);
                });
            }
        });
        (server, attaches, typed)
    }

    /// An idle screen whose prompt row is empty needs no clear: one probe
    /// attach, no keystroke.
    #[tokio::test]
    async fn clear_unless_empty_skips_an_empty_composer() {
        use std::sync::atomic::Ordering;
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let frame = "\x1b[2J\x1b[1;1H\u{2502} > \u{2502}\x1b[2;1H  ? for shortcuts";
        let (server, attaches, typed) = spawn_idle_worker(listener, frame);

        let started = tokio::time::Instant::now();
        let outcome =
            attach_clear_composer_unless_empty(&sock, "aaaaaaaa", false, false).await.unwrap();
        let took = started.elapsed();
        assert_eq!(outcome, ComposerClear::Skipped);
        assert!(took < wait_ms(700), "the probe must settle early, took {took:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(attaches.load(Ordering::SeqCst), 1, "only the probe attaches");
        assert!(typed.lock().unwrap().is_empty(), "no key may reach the composer");
        server.abort();
    }

    /// A draft on screen, a screen with no prompt row and a silent attach all
    /// keep the clear: exactly `CLEAR_COMPOSER_LINES` Ctrl+U+Backspace steps.
    #[tokio::test]
    async fn clear_unless_empty_clears_otherwise() {
        use std::sync::atomic::Ordering;
        let frames = [
            "\x1b[2J\x1b[1;1H\u{2502} > restored draft \u{2502}",
            "\x1b[2J\x1b[1;1H\u{2502} > \u{2502}\x1b[2;1H\u{2502}   [Image #1] \u{2502}",
            "  Read(foo.rs)\n",
            "",
        ];
        for frame in frames {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("control.sock");
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let (server, attaches, typed) = spawn_idle_worker(listener, frame);

            let outcome =
                attach_clear_composer_unless_empty(&sock, "aaaaaaaa", false, false).await.unwrap();
            assert_eq!(outcome, ComposerClear::Cleared, "frame {frame:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(attaches.load(Ordering::SeqCst), 2, "probe then clear, frame {frame:?}");
            assert_eq!(
                *typed.lock().unwrap(),
                b"\x15\x7f".repeat(CLEAR_COMPOSER_LINES),
                "frame {frame:?}"
            );
            server.abort();
        }
    }

    /// A menu on the screen gets no key, whatever the submit waits for and
    /// before a reply is typed.
    #[tokio::test]
    async fn an_open_menu_gets_no_key() {
        let frame = "\x1b[2J\x1b[1;1H Do you want to proceed?\x1b[2;1H \u{276f} 1. Yes\
                     \x1b[3;1H   2. No";
        let dir = tempfile::tempdir().unwrap();
        let transcript = SubmitConfirm::Transcript { path: dir.path().join("none"), baseline: 0 };
        for (i, confirm) in
            [Some(SubmitConfirm::Repaint), Some(SubmitConfirm::Composer), Some(transcript), None]
                .into_iter()
                .enumerate()
        {
            let sock = dir.path().join(format!("{i}.sock"));
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let (server, _, typed) = spawn_idle_worker(listener, frame);
            let (result, want) = match &confirm {
                Some(confirm) => (
                    Box::pin(attach_submit(&sock, "aaaaaaaa", "", confirm)).await,
                    QuestionOpen::BeforeEnter,
                ),
                None => (
                    attach_clear_composer_unless_empty(&sock, "aaaaaaaa", false, false)
                        .await
                        .map(|_| ()),
                    QuestionOpen::BeforeTyping,
                ),
            };
            let err = result.expect_err("a menu refuses the message");
            assert_eq!(err.downcast_ref::<QuestionOpen>(), Some(&want), "{confirm:?}");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(typed.lock().unwrap().is_empty(), "{confirm:?}");
            server.abort();
        }
    }

    /// Transcript mode stops re-pressing Enter once two presses each drew a
    /// repaint without transcript growth: the message most likely landed and
    /// the transcript is lagging, and a third Enter could submit again.
    #[tokio::test]
    async fn attach_submit_caps_enters_that_probably_landed() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let transcript = dir.path().join("session.jsonl");
        std::fs::write(&transcript, "{\"type\":\"assistant\"}\n").unwrap();
        let baseline = std::fs::metadata(&transcript).unwrap().len();
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut req = String::new();
            reader.read_line(&mut req).await.unwrap();
            write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();

            let mut key = [0_u8; 1];
            for _ in 0..2 {
                reader.read_exact(&mut key).await.unwrap();
                assert_eq!(key[0], b'\r');
                write_half.write_all(b"turn started, composer empty").await.unwrap();
                write_half.flush().await.unwrap();
            }
            let mut rest = Vec::new();
            reader.read_to_end(&mut rest).await.unwrap();
            assert!(rest.is_empty(), "a third Enter was sent: {rest:?}");
        });

        let err = attach_submit(
            &sock,
            "aaaaaaaa",
            "",
            &SubmitConfirm::Transcript { path: transcript, baseline },
        )
        .await
        .expect_err("unconfirmed submit must not report success");
        assert!(err.to_string().contains("double submit"), "unexpected error: {err}");
        server.await.unwrap();
    }

    /// A dead worker (server FIN right after the ack) must surface as an error,
    /// not a silent success.
    #[tokio::test]
    async fn attach_submit_errors_on_detach() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read_half, mut write_half) = stream.into_split();
            let mut reader = BufReader::new(read_half);
            let mut req = String::new();
            reader.read_line(&mut req).await.unwrap();
            write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();
        });

        let err = attach_submit(&sock, "aaaaaaaa", "", &SubmitConfirm::Repaint)
            .await
            .expect_err("FIN must be an error");
        assert!(err.to_string().contains("detached"), "unexpected error: {err}");
        server.await.unwrap();
    }

    /// Fake busy worker: it streams a spinner forever (so no quiet window and
    /// no meaningful repaint signal exists), swallows the first Enter, and
    /// empties its composer on the second. Every fresh attach repaints the
    /// current screen, which is what the probe reads.
    fn spawn_busy_worker(
        listener: tokio::net::UnixListener,
        enters: std::sync::Arc<std::sync::atomic::AtomicU32>,
        swallow: u32,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let enters = std::sync::Arc::clone(&enters);
                tokio::spawn(async move {
                    use std::sync::atomic::Ordering;
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut req = String::new();
                    if reader.read_line(&mut req).await.unwrap_or(0) == 0 {
                        return;
                    }
                    write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();
                    let submitted = enters.load(Ordering::SeqCst) > swallow;
                    let frame: &[u8] = if submitted {
                        b"\x1b[2J\x1b[1;1H\xc2\xb7 Pollinating\xe2\x80\xa6\x1b[3;1H\
                          \xe2\x94\x82 > \xe2\x94\x82"
                    } else {
                        b"\x1b[2J\x1b[1;1H\xc2\xb7 Pollinating\xe2\x80\xa6\x1b[3;1H\
                          \xe2\x94\x82 > [Pasted text #7 +3 lines] \xe2\x94\x82"
                    };
                    write_half.write_all(frame).await.unwrap();
                    write_half.flush().await.unwrap();

                    let mut key = [0_u8; 1];
                    loop {
                        tokio::select! {
                            read = reader.read(&mut key) => match read {
                                Ok(0) | Err(_) => return,
                                Ok(_) => if key[0] == b'\r' {
                                    enters.fetch_add(1, Ordering::SeqCst);
                                },
                            },
                            () = tokio::time::sleep(wait_ms(100)) => {
                                if write_half.write_all(b"\x1b[1;1H\xc2\xb7 spinning").await.is_err()
                                {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        })
    }

    /// The reported defect: mid-turn, with an image + multiline paste, the first
    /// Enter is swallowed while the composer ingests. The probe must notice the
    /// draft is still there and land a second Enter within seconds.
    #[tokio::test]
    async fn attach_submit_probed_re_presses_until_the_composer_empties() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let enters = std::sync::Arc::new(AtomicU32::new(0));
        let server = spawn_busy_worker(listener, std::sync::Arc::clone(&enters), 1);

        let started = std::time::Instant::now();
        attach_submit(&sock, "aaaaaaaa", "", &SubmitConfirm::Composer)
            .await
            .expect("submit should confirm once the composer empties");
        assert_eq!(enters.load(Ordering::SeqCst), 2, "one swallowed Enter, one that landed");
        assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
        server.abort();
    }

    /// A composer that empties on the first Enter must not get a second one —
    /// mid-turn that would queue a stray empty message.
    #[tokio::test]
    async fn attach_submit_probed_presses_once_when_the_first_enter_lands() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let enters = std::sync::Arc::new(AtomicU32::new(0));
        let server = spawn_busy_worker(listener, std::sync::Arc::clone(&enters), 0);

        attach_submit(&sock, "aaaaaaaa", "", &SubmitConfirm::Composer)
            .await
            .expect("submit should confirm on the first Enter");
        assert_eq!(enters.load(Ordering::SeqCst), 1, "exactly one Enter");
        server.abort();
    }

    /// A text typed into an open prompt can choose an option, so one bad look must not end the wait.
    #[tokio::test]
    async fn an_unreadable_screen_ends_no_prompt() {
        for (frame, over) in [
            ("\u{2500}\u{2500}\r\n\u{276f} \r\n\u{2500}\u{2500}\r\n", true),
            (" Do you want to proceed?\r\n \u{276f} 1. Yes\r\n   2. No\r\n", false),
            ("", false),
            ("\u{b7} Pollinating\u{2026}\r\n", false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("control.sock");
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let (server, _, _) = spawn_idle_worker(listener, frame);
            assert_eq!(menu_is_over(&sock, "aaaaaaaa").await, over, "{frame:?}");
            server.abort();
        }
    }

    /// The reported fault: the first Enter queued the message, claude wrote its hint into the empty
    /// input, and the hint counted as the draft. One Enter, and it is confirmed.
    #[tokio::test]
    async fn a_queued_message_gets_no_second_enter() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let hint = "\u{1b}[2J\u{2500}\u{2500}\r\n\u{276f}\u{a0}\u{1b}[39m\u{1b}[7mP\u{1b}[27m\u{1b}[2mress up \
                    to edit queued messages\u{1b}[22m\r\n\u{2500}\u{2500}\r\n";
        let (server, _, typed) = spawn_idle_worker(listener, hint);
        Box::pin(attach_submit(&sock, "aaaaaaaa", "", &SubmitConfirm::Composer)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(typed.lock().unwrap().as_slice(), b"\r");
        server.abort();
    }

    fn standing<'a>(
        confirm: &'a SubmitConfirm,
        stop: &'a CancellationToken,
        slow_after: Duration,
    ) -> Standing<'a> {
        Standing { text: "line", confirm, pressed: true, edited: false, stop, slow_after }
    }

    /// The message went in and a person writes, or claude suggests something: no Enter sends that.
    /// A message whose menu closed over an empty line may have gone in with the answer's Enter: it
    /// is not reported as failed, since it would be sent twice.
    #[tokio::test]
    async fn what_is_not_the_message_gets_no_enter() {
        let boxed =
            "\x1b[2J\x1b[1;1H\u{2500}\u{2500}\x1b[2;1H\u{276f} DRAFT\x1b[3;1H\u{2500}\u{2500}";
        for (draft, pressed, want) in [
            ("run the tests", true, Stood::Unclear),
            ("run the tests", false, Stood::OutOfSight),
            ("", false, Stood::OutOfSight),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("control.sock");
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let frame: &'static str = boxed.replace("DRAFT", draft).leak();
            let (server, _, typed) = spawn_idle_worker(listener, frame);
            let path = dir.path().join("none");
            let confirm = SubmitConfirm::Transcript { path, baseline: 0 };
            let stop = CancellationToken::new();
            let message = Standing { pressed, ..standing(&confirm, &stop, Duration::from_mins(1)) };
            let wait =
                attach_submit_patiently(&sock, "aaaaaaaa", &message, |_| std::future::ready(()));
            let stood = tokio::time::timeout(Duration::from_secs(5), Box::pin(wait)).await;
            assert_eq!(stood.expect("it ends"), want, "{draft:?}, pressed: {pressed}");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(typed.lock().unwrap().is_empty(), "{draft:?}");
            server.abort();
        }
    }

    #[test]
    fn a_standing_message_is_lost_only_with_its_worker() {
        assert_eq!(unreadable(true, false, 13), None);
        assert_eq!(unreadable(true, false, 14), Some(Stood::OutOfSight));
        assert_eq!(unreadable(true, true, 1), Some(Stood::Lost));
        assert_eq!(unreadable(false, false, 3), Some(Stood::Unclear));
    }

    /// The reported fault: a loaded worker swallows more Enters than the submit presses. The
    /// message is still taken in the end, with one Enter more and no letter typed again, and the
    /// sender is told once that it stood there.
    #[tokio::test]
    async fn a_message_that_stands_is_taken_in_the_end() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let enters = std::sync::Arc::new(AtomicU32::new(0));
        let server = spawn_busy_worker(listener, std::sync::Arc::clone(&enters), 6);
        let confirm = SubmitConfirm::Composer;
        let err = Box::pin(attach_submit(&sock, "aaaaaaaa", "", &confirm)).await.unwrap_err();
        assert!(err.to_string().contains("still in the composer"), "{err}");

        let (stop, told) = (CancellationToken::new(), AtomicU32::new(0));
        let say = |menu: bool| {
            assert!(!menu);
            told.fetch_add(1, Ordering::SeqCst);
            std::future::ready(())
        };
        let message = standing(&confirm, &stop, Duration::ZERO);
        let stood = Box::pin(attach_submit_patiently(&sock, "aaaaaaaa", &message, say)).await;
        assert_eq!(stood, Stood::Taken);
        assert_eq!(enters.load(Ordering::SeqCst), 7, "six swallowed, one that landed");
        assert_eq!(told.load(Ordering::SeqCst), 1);
        server.abort();
    }

    /// A message, one that somebody edits in the terminal, still standing when its worker ends or the session is removed was not delivered,
    /// and nobody is told before its time.
    #[tokio::test]
    async fn a_message_that_stands_to_the_end_is_lost() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for (removed, words) in [(false, None), (true, None), (true, Some("line and I"))] {
            let dir = tempfile::tempdir().unwrap();
            let sock = dir.path().join("control.sock");
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let gone = std::sync::Arc::new(AtomicBool::new(false));
            let ended = std::sync::Arc::clone(&gone);
            let keys = Typed::default();
            let typed = std::sync::Arc::clone(&keys);
            let looks = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let looked = std::sync::Arc::clone(&looks);
            let server = tokio::spawn(async move {
                for changed in 0.. {
                    let Ok((stream, _)) = listener.accept().await else { return };
                    looked.fetch_add(1, Ordering::SeqCst);
                    let gone = ended.load(Ordering::SeqCst);
                    let typed = std::sync::Arc::clone(&typed);
                    tokio::spawn(async move {
                        let (read_half, mut write_half) = stream.into_split();
                        let mut reader = BufReader::new(read_half);
                        let mut req = String::new();
                        let _ = reader.read_line(&mut req).await;
                        if gone {
                            let _ = write_half.write_all(b"{\"ok\":true,\"alive\":false}\n").await;
                            return;
                        }
                        let draft = match words {
                            Some(words) if changed > 0 => words.to_owned(),
                            Some(_) => "line".to_owned(),
                            None => format!("line {changed}"),
                        };
                        let screen = format!("{{\"ok\":true}}\n> {draft}\n");
                        let _ = write_half.write_all(screen.as_bytes()).await;
                        let mut rest = Vec::new();
                        let _ = reader.read_to_end(&mut rest).await;
                        typed.lock().unwrap().extend(rest);
                    });
                }
            });
            let (stop, confirm) = (CancellationToken::new(), SubmitConfirm::Composer);
            let message = standing(&confirm, &stop, Duration::from_mins(1));
            let told = AtomicBool::new(false);
            let say = |_| {
                told.store(true, Ordering::SeqCst);
                std::future::ready(())
            };
            let wait = Box::pin(attach_submit_patiently(&sock, "aaaaaaaa", &message, say));
            let end = async {
                tokio::time::sleep(Duration::from_millis(1600)).await;
                while words.is_some() && looks.load(Ordering::SeqCst) < 5 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                if removed {
                    stop.cancel();
                } else {
                    gone.store(true, Ordering::SeqCst);
                }
            };
            let bound = Duration::from_secs(20);
            let (stood, ()) = tokio::join!(tokio::time::timeout(bound, wait), end);
            assert_eq!(stood.expect("it ends"), Stood::Lost, "{removed}, {words:?}");
            assert!(!told.load(Ordering::SeqCst), "nobody is told so soon");
            assert!(keys.lock().unwrap().is_empty(), "no Enter into a draft that is being changed");
            server.abort();
        }
    }

    /// An unreadable screen (no composer row at all) must stop after
    /// `MAX_UNKNOWN` probes rather than pressing Enter six times.
    #[tokio::test]
    async fn attach_submit_probed_stops_pressing_on_unreadable_screens() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("control.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        let enters = std::sync::Arc::new(AtomicU32::new(0));
        let counter = std::sync::Arc::clone(&enters);
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else { return };
                let counter = std::sync::Arc::clone(&counter);
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut req = String::new();
                    if reader.read_line(&mut req).await.unwrap_or(0) == 0 {
                        return;
                    }
                    write_half.write_all(b"{\"ok\":true,\"op\":\"attach\"}\n").await.unwrap();
                    let mut key = [0_u8; 1];
                    loop {
                        tokio::select! {
                            read = reader.read(&mut key) => match read {
                                Ok(0) | Err(_) => return,
                                Ok(_) => if key[0] == b'\r' {
                                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                },
                            },
                            () = tokio::time::sleep(wait_ms(100)) => {
                                if write_half.write_all(b"  Read(foo.rs)\n").await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
        });

        let err = attach_submit(&sock, "aaaaaaaa", "", &SubmitConfirm::Composer)
            .await
            .expect_err("an unreadable screen cannot confirm a submit");
        assert!(err.to_string().contains("composer"), "unexpected error: {err}");
        assert_eq!(enters.load(Ordering::SeqCst), 2, "capped at MAX_UNKNOWN Enters");
        server.abort();
    }
}
