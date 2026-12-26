//! What a client key's socket is given to relay: the server's events, and for the
//! sessions whose text it watches also what the gateway reads off the model's
//! answers, since the daemon of a background session streams no text.
//!
//! It stands before the socket's filters, so gateway text passes them like any
//! event. It only listens to the bus: an answer never waits for it.

use std::collections::HashMap;
use std::sync::Arc;

use cctui_crypto::redact::{
    self, CompiledPatterns, Held, UserLiterals, mask_user_text, redact_json, split_streamed,
    split_streamed_secrets,
};
use cctui_proto::ws::ServerEvent;
use cctui_server_kernel::bus::{ServerFrame, VOICE_WATCH_REFRESH, VoiceEvent};
use cctui_server_kernel::mainline::{Delta, MainThread, ends_turn, prompt_of};
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use crate::auth::{CredentialCheck, Standing};
use crate::context::SessionsContext;

/// Which sessions' text the socket watches. Closed, it releases all of them.
pub type Watches = mpsc::Sender<(String, bool)>;

/// As many frames as the bus itself keeps for a slow socket.
const FRAMES: usize = 256;
/// The gateway names a request by the last 16 KiB of its user text.
const PROMPT_TAIL: usize = 8 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Daemon,
    Gateway,
}

#[derive(Default)]
struct Watched {
    main: MainThread,
    /// Who streamed first in this turn, and so streams all of it.
    source: Option<Source>,
    literals: UserLiterals,
    mask: Option<Arc<Mask>>,
}

struct Mask {
    of: (bool, Vec<(String, String)>),
    patterns: CompiledPatterns,
    /// A pattern of the owner can match over a space, where [`split_streamed_secrets`]
    /// lets go: nothing is certain before the block's end.
    whole_blocks: bool,
}

/// Rather too often than once too few: a wrong yes only makes the text come later.
fn matches_over_words(regex: &str) -> bool {
    let regex = regex.replace(r"\.", "").replace(r"[^\s", "[");
    [" ", ".", "[^", "[:", r"\s", r"\W", r"\D", r"\n", r"\r", r"\t", r"\x", r"\p", r"\P"]
        .iter()
        .any(|part| regex.contains(part))
}

impl Mask {
    /// As the daemon masks the finished message, without the correlation suffix.
    fn new(of: (bool, Vec<(String, String)>)) -> Self {
        Self {
            patterns: redact::compile(of.0, &of.1, &[]).honouring_unredacted(),
            whole_blocks: of.0 && of.1.iter().any(|(_, regex)| matches_over_words(regex)),
            of,
        }
    }

    fn all(&self, text: String) -> String {
        let mut text = Value::from(text);
        redact_json(&mut text, &self.patterns);
        text.as_str().unwrap_or_default().to_owned()
    }
}

struct Merge<S> {
    state: S,
    watcher: Uuid,
    out: broadcast::Sender<ServerFrame>,
    watched: HashMap<String, Watched>,
    spans: Held,
    secrets: Held,
}

#[must_use]
pub fn merged<S: SessionsContext>(
    state: S,
    credential: impl CredentialCheck,
) -> (broadcast::Receiver<ServerFrame>, Watches) {
    let (out, frames) = broadcast::channel(FRAMES);
    let (watches, changes) = mpsc::channel(32);
    let (server, voice) = (state.bus().subscribe_server(), state.bus().subscribe_voice());
    let merge = Merge {
        state,
        watcher: Uuid::new_v4(),
        out,
        watched: HashMap::new(),
        spans: Held::default(),
        secrets: Held::default(),
    };
    tokio::spawn(merge.run(changes, server, voice, credential));
    (frames, watches)
}

impl<S: SessionsContext> Merge<S> {
    async fn run(
        mut self,
        mut changes: mpsc::Receiver<(String, bool)>,
        mut server: broadcast::Receiver<ServerFrame>,
        mut voice: broadcast::Receiver<VoiceEvent>,
        credential: impl CredentialCheck,
    ) {
        let mut refresh = tokio::time::interval(VOICE_WATCH_REFRESH);
        let mut open = true;
        // The socket still says why it closes when the watches are over.
        while self.out.receiver_count() > 0 {
            // The gateway publishes before the harness has the bytes, so with its
            // text first the daemon's copy always comes second.
            tokio::select! {
                biased;
                change = changes.recv(), if open => match change {
                    Some((session, true)) => self.watch(session).await,
                    Some((session, false)) => self.unwatch(&session),
                    None => {
                        open = false;
                        self.release();
                    }
                },
                _ = refresh.tick() => {
                    // A socket nobody reads from never gets to its own check of the key.
                    if credential.standing().await == Standing::Lapsed {
                        self.release();
                    }
                    for session in self.watched.keys() {
                        self.beacon(session, true);
                    }
                }
                event = voice.recv() => match event {
                    Ok(event) => self.on_voice(event).await,
                    Err(RecvError::Lagged(_)) => {
                        // Half a secret would no longer be known for one.
                        self.watched.values_mut().for_each(|w| w.main.forget_requests());
                    }
                    Err(RecvError::Closed) => break,
                },
                frame = server.recv() => match frame {
                    Ok(frame) => self.on_server(frame),
                    Err(RecvError::Lagged(_)) => self.send(ServerEvent::Resync { session_id: None }),
                    Err(RecvError::Closed) => break,
                },
            }
        }
        self.release();
    }

    fn release(&mut self) {
        for session in std::mem::take(&mut self.watched).into_keys() {
            self.unwatch(&session);
        }
    }

    fn beacon(&self, session: &str, on: bool) {
        let (session_id, watcher) = (session.to_owned(), self.watcher);
        self.state.bus().publish_voice(VoiceEvent::Watch { session_id, watcher, on });
    }

    fn send(&self, event: ServerEvent) {
        if let Some(frame) = ServerFrame::encode(event) {
            let _ = self.out.send(frame);
        }
    }

    #[tracing::instrument(target = "otel", skip_all, fields(session_id = %session))]
    async fn watch(&mut self, session: String) {
        self.beacon(&session, true);
        let mut watched = Watched::default();
        // The prompt under way was echoed before anybody listened.
        let prompt: sqlx::Result<Option<String>> = sqlx::query_scalar(
            "SELECT payload->>'text' FROM stream_events WHERE session_id = $1 \
             AND event_type = 'message' AND payload->>'role' = 'user' \
             AND payload->>'text' IS NOT NULL ORDER BY id DESC LIMIT 1",
        )
        .bind(&session)
        .fetch_optional(self.state.pool())
        .await;
        if let Ok(Some(prompt)) = prompt {
            watched.main.prompt(prompt_tail(&prompt));
        }
        self.watched.insert(session, watched);
    }

    fn unwatch(&mut self, session: &str) {
        self.beacon(session, false);
        self.watched.remove(session);
        self.spans.forget(session);
        self.secrets.forget(session);
    }

    async fn on_voice(&mut self, event: VoiceEvent) {
        let (session, item, delta) = match event {
            VoiceEvent::Request { session_id, request_id, user_text, literals } => {
                let Some(watched) = self.watched.get_mut(&session_id) else { return };
                let mask = mask_for(&self.state, &session_id, watched.mask.take()).await;
                for literal in literals {
                    watched.literals.insert(&literal);
                }
                // The echo of the prompt is masked, and an unknown request's text is dropped.
                if let Some(mask) = &mask {
                    let text = mask_user_text(&user_text, &watched.literals).0.into_owned();
                    watched.main.request(request_id, &mask.all(text));
                } else {
                    watched.main.forget_requests();
                }
                watched.mask = mask;
                return;
            }
            VoiceEvent::Delta { session_id, item_id, delta } => (session_id, item_id, delta),
            // No text stands for the end, so it waits in line with what is held.
            VoiceEvent::DeltaEnd { session_id, item_id } => (session_id, item_id, String::new()),
            _ => return,
        };
        let Some(watched) = self.watched.get_mut(&session) else { return };
        let deltas = watched.main.delta(item, delta);
        self.show(&session, deltas);
    }

    fn on_server(&mut self, frame: ServerFrame) {
        let (session, prompt) = match &*frame.event {
            ServerEvent::TextDelta { session_id, .. } => {
                if let Some(watched) = self.watched.get_mut(session_id)
                    && *watched.source.get_or_insert(Source::Daemon) == Source::Gateway
                {
                    return;
                }
                (session_id, None)
            }
            ServerEvent::Stream { session_id, data } => {
                if let Some(watched) = self.watched.get_mut(session_id)
                    && ends_turn(data)
                {
                    watched.source = None;
                }
                (session_id, prompt_of(data))
            }
            _ => {
                let _ = self.out.send(frame);
                return;
            }
        };
        let _ = self.out.send(frame.clone());
        if let Some(prompt) = prompt
            && let Some(watched) = self.watched.get_mut(session)
        {
            let deltas = watched.main.prompt(prompt_tail(prompt));
            self.show(session, deltas);
        }
    }

    fn show(&mut self, session: &str, deltas: Vec<Delta>) {
        for (item, delta) in deltas {
            let Some(watched) = self.watched.get_mut(session) else { return };
            let source = *watched.source.get_or_insert(Source::Gateway);
            let shown = self.masked(session, &item, &delta);
            if source == Source::Gateway && !shown.is_empty() {
                self.send(ServerEvent::TextDelta {
                    session_id: session.to_owned(),
                    item_id: item,
                    delta: shown,
                });
            }
        }
    }

    /// What of `delta` can be shown by now; the rest waits for the item's next one.
    fn masked(&mut self, session: &str, item: &str, delta: &str) -> String {
        let Some(Watched { literals, mask: Some(mask), .. }) = self.watched.get(session) else {
            return String::new();
        };
        let ends = delta.is_empty();
        let raw = self.spans.take(session, item) + delta;
        let (mut text, hold) = split_streamed(&raw, literals);
        if ends {
            text += &mask_user_text(&hold, literals).0;
        } else if !hold.is_empty() {
            self.spans.put(session, item, hold);
        }
        let raw = self.secrets.take(session, item) + &text;
        if ends {
            return mask.all(raw);
        }
        let (shown, hold) = if mask.whole_blocks {
            (String::new(), raw)
        } else {
            split_streamed_secrets(&raw, &mask.patterns)
        };
        if !hold.is_empty() {
            self.secrets.put(session, item, hold);
        }
        shown
    }
}

fn prompt_tail(prompt: &str) -> &str {
    &prompt[prompt.ceil_char_boundary(prompt.len().saturating_sub(PROMPT_TAIL))..]
}

/// The mask of the owner's settings as they are now; `None` when they cannot be
/// read, and then nothing is shown.
#[tracing::instrument(target = "otel", skip_all, fields(session_id = %session))]
async fn mask_for<S: SessionsContext>(
    state: &S,
    session: &str,
    last: Option<Arc<Mask>>,
) -> Option<Arc<Mask>> {
    let config = async {
        let placed = crate::routes::hidden_owners::placement(state.pool(), session).await?;
        let Some(machine) = placed.and_then(|p| p.machine) else { return Ok(None) };
        crate::targets::daemon::reconcile::load_scrub_config(state, machine).await.map(Some)
    };
    let config = config.await.unwrap_or_else(|e: sqlx::Error| {
        tracing::error!(session_id = %session, "db error (client text mask): {e}");
        None
    })?;
    let of = (config.enabled, config.patterns.into_iter().map(|p| (p.name, p.regex)).collect());
    Some(last.filter(|mask| mask.of == of).unwrap_or_else(|| Arc::new(Mask::new(of))))
}

#[cfg(test)]
mod tests {
    use super::matches_over_words;

    #[test]
    fn a_pattern_that_can_match_a_space_is_told_from_one_that_cannot() {
        for regex in [r"NEST \d+", r"a.c", r"pass:\s*\S+", r"x[^,]+", r"\D{9}", r"[[:print:]]+"] {
            assert!(matches_over_words(regex), "{regex}");
        }
        for regex in [r"NEST-\d{4}", r"acme\.com/\w+", r"tok_\S+", r"key-[^\s,]+"] {
            assert!(!matches_over_words(regex), "{regex}");
        }
    }
}
