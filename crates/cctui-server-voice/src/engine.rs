//! The voice conversation loop, independent of the socket and the speech
//! upstream: utterances in, control frames and synthesized sentences out.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use cctui_proto::voice::{
    SpokenStyle, VoiceClientMsg, VoiceCommand, VoiceQueued, VoiceServerMsg, VoiceSession,
    VoiceState,
};
use cctui_server_kernel::bus::VoiceFate;
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until};
use tracing::Instrument;
use uuid::Uuid;

use super::attach::Attachments;
use super::audio::{MAX_CHUNK_BYTES, split_utterance};
use super::desk::{Desk, Named, Route, SharedDesk, spoken_name};
use super::mainline::{Delta, MainThread, squash};
use super::resume::{Claim, Floor, Place};
use super::text::{SentenceBuffer, spoken_prompt, unsaid};
use crate::command::StopWord;
use crate::similar::echoes;
use crate::speech::{SpeechError, SttEvent, SttStream};

pub type AudioStream = BoxStream<'static, Result<Bytes, String>>;

/// What the loop needs from the server: speech both ways and the session.
pub trait VoiceBackend: Send + Sync + 'static {
    /// `language` is the spoken language picked for the session, `None` for
    /// the instance default.
    fn transcribe(
        &self,
        audio: Bytes,
        language: Option<&str>,
    ) -> impl Future<Output = Result<String, String>> + Send;
    /// As `transcribe`, for what is said to nobody: leaves no span and no log line.
    fn peek(
        &self,
        audio: Bytes,
        language: Option<&str>,
    ) -> impl Future<Output = Result<String, String>> + Send;
    /// Loads the speech-to-text model `language` routes to, so the next
    /// utterance does not pay for the load.
    fn warm_up(&self, language: Option<&str>) -> impl Future<Output = Result<(), String>> + Send;
    /// How long the model `language` routes to may rest before it is warmed again.
    fn keepalive(&self, language: Option<&str>) -> Duration;
    /// Whether the model `language` routes to transcribes live.
    fn streams(&self, language: Option<&str>) -> bool;
    /// Speech the browser gathers before sending a part to a batch model;
    /// `None` keeps its default.
    fn min_part_ms(&self) -> Option<u32>;
    fn stream(
        &self,
        language: Option<&str>,
    ) -> impl Future<Output = Result<SttStream, SpeechError>> + Send;
    fn synthesize(
        &self,
        text: &str,
        voice: Option<&str>,
    ) -> impl Future<Output = Result<AudioStream, String>> + Send;
    /// `to` is a session of the [`VoiceBackend::desk`]; `None` is the only one.
    /// `own`: these are surely the user's words, and no echo of a reply.
    fn send_message(
        &self,
        to: Option<String>,
        text: String,
        own: bool,
    ) -> impl Future<Output = Result<Delivery, String>> + Send;
    fn interrupt(&self, to: Option<String>) -> impl Future<Output = Result<(), String>> + Send;
    /// The user said this stop word over a reply. It goes to no session, and what
    /// they have lent has to stop all the same.
    fn said_stop(&self, _word: &str) -> impl Future<Output = ()> + Send {
        async {}
    }
    /// The app that would act on `text`, said to this session, were it surely
    /// the user's.
    fn lost_on(
        &self,
        _to: Option<&str>,
        _text: &str,
    ) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }
    /// Something else was said over a reply, which goes to no session. The same
    /// answer as [`Self::lost_on`], for any session.
    fn said_over(&self, _text: &str) -> impl Future<Output = Option<String>> + Send {
        async { None }
    }
    /// Set when the conversation covers several sessions.
    fn desk(&self) -> Option<SharedDesk> {
        None
    }
    /// The session that continues this one, asked before each message: one to
    /// an archived session is lost.
    fn heir(&self, _session: &str) -> impl Future<Output = Option<Heir>> + Send {
        async { None }
    }
    /// The sessions the user can name now, most recent first.
    fn roster(&self) -> impl Future<Output = Vec<Named>> + Send {
        async { Vec::new() }
    }
    /// Whether the user may speak with this session at all.
    fn permits(&self, _session: &str) -> impl Future<Output = bool> + Send {
        async { true }
    }
    /// What waits on screen for the user in this session, which a message
    /// closes: a plan (`true`) or a question.
    fn open_prompt(&self, _session: &str) -> impl Future<Output = Option<bool>> + Send {
        async { None }
    }
    /// Whether a turn runs in this session: nothing tells of one that began before
    /// it was listened to.
    fn in_turn(&self, _session: &str) -> impl Future<Output = bool> + Send {
        async { false }
    }
    /// Streams the text of this session from now on.
    fn follow(&self, _session: String) -> impl Future<Output = ()> + Send {
        async {}
    }
    /// Has this connection speak for the user instead of their other devices.
    fn speaks(
        &self,
        _conversation: &str,
        _ticket: Option<i64>,
        _device: Option<String>,
    ) -> Option<Floor> {
        None
    }
    /// The user ended this call.
    fn ends(&self, _conversation: String) {}
    /// The user's messages that left and have not arrived, oldest first.
    fn on_their_way(&self) -> impl Future<Output = Vec<OnItsWay>> + Send {
        async { Vec::new() }
    }
    /// Tells the user's conversations on every pod.
    fn publish(&self, _event: Parting) {}
    /// Takes `conversation` over from its previous connection, wherever that is.
    fn take_over(
        &self,
        conversation: &str,
        utterances: u32,
        again: bool,
    ) -> impl Future<Output = Claim> + Send;
}

#[derive(Debug)]
pub enum Inbound {
    /// A whole utterance, or the last part of one: 16 kHz mono 16-bit PCM.
    Audio(Bytes),
    /// A non-final part of the utterance being spoken.
    Part(Bytes),
    /// Only to tell whether it is a command.
    Peek(Bytes),
    /// Only to tell whether it is a stop word, said over a reply.
    StopPeek(Bytes),
    /// The utterance being spoken ended with no more audio.
    UtteranceEnd,
    Control(VoiceClientMsg),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outbound {
    Control(VoiceServerMsg),
    Audio(Bytes),
}

/// What the session says, as the socket glue reads it off the bus.
#[derive(Debug, PartialEq, Eq)]
pub enum Signal {
    /// A prompt reached the agent: a new turn starts.
    TurnStart(String),
    /// A model request the gateway streams, by its latest user text.
    Request {
        id: String,
        user_text: String,
    },
    /// Streamed text of the block `item`.
    Delta {
        item: String,
        text: String,
    },
    /// A final assistant prose block.
    Text(Block),
    TurnEnd,
    /// Another session continues `from`.
    Superseded {
        from: String,
        heir: Heir,
    },
    /// A session has something to say at a quiet moment.
    Queued(Queued),
    /// The device that spoke before had this left of `session`.
    HandedOff {
        session: String,
        heard: String,
        lines: Vec<String>,
    },
    /// What became of a message that was kept.
    Settled {
        id: Uuid,
        session: String,
        fate: VoiceFate,
    },
    /// Something above from one session of several.
    Of {
        session: String,
        signal: Box<Self>,
    },
}

/// What a session wants to say when nobody else talks. The browser, which
/// alone knows when that is, keeps it until then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub id: String,
    pub session_id: String,
    pub text: String,
    /// The user is needed.
    pub urgent: bool,
    /// What the session queued before is outdated.
    pub replaces: bool,
}

/// What a device that loses the voice leaves to the next one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parting {
    Lines { session: String, heard: String, lines: Vec<String> },
    Queued(Queued),
}

/// The lines of this device when it lost the voice, until its page says which
/// of them were heard.
struct Leaving {
    generation: u64,
    lines: Vec<Option<String>>,
    /// Handed to the page.
    done: usize,
    until: Instant,
}

/// How long a page may take to say what was heard.
const PAGE_ANSWER: Duration = Duration::from_secs(1);
/// How long a page may take to let go of its call before its connection is cut:
/// nothing its microphone hears arrives after that.
const CUT: Duration = Duration::from_secs(10);
/// How long a device that starts leaves streamed text alone, for the one before
/// to say how far it had got.
const HAND_OFF: Duration = Duration::from_millis(1500);
/// Lines heard before that are enough to find the place in a block.
const HEARD_LINES: usize = 60;
const MAX_HANDED: usize = 20;

/// How a message left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// It is kept under this id until its daemon has confirmed it, whatever
    /// becomes of this connection. [`Signal::Settled`] says how it went.
    Kept(Uuid),
    /// A follow-up is starting. As its `instruction` the follow-up has the
    /// message already, or, should it fail, the session it was for gets it;
    /// else it goes to the one that has started. It is kept like
    /// [`Self::Kept`], and not to be sent again.
    Handed {
        id: Uuid,
        instruction: bool,
    },
}

impl Delivery {
    /// What it is kept under, and whether it is a follow-up's instruction.
    const fn kept(self) -> Option<(Uuid, bool)> {
        match self {
            Self::Sent => None,
            Self::Kept(id) => Some((id, false)),
            Self::Handed { id, instruction } => Some((id, instruction)),
        }
    }
}

/// A message that left for `session_id` and has not arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnItsWay {
    pub session_id: String,
    pub id: Uuid,
    /// As it was handed to [`VoiceBackend::send_message`].
    pub text: String,
    /// As in [`Delivery::Handed`].
    pub instruction: bool,
}

impl From<OnItsWay> for VoiceServerMsg {
    fn from(OnItsWay { session_id, id, text, instruction }: OnItsWay) -> Self {
        Self::Handed { session_id, turn_id: id.to_string(), text, instruction }
    }
}

/// The session that continues another one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heir {
    pub to: Named,
    /// The one before is archived. If not, it is still at work.
    pub archived: bool,
}

/// A message its session has not begun to work on.
#[derive(Debug)]
struct Unanswered {
    to: String,
    message: String,
    /// As in [`VoiceBackend::send_message`].
    own: bool,
    /// It has left.
    sent: bool,
    /// The server sees to it that it arrives: it is not to be sent again.
    handed: bool,
    /// As in [`Delivery::Kept`].
    kept: Option<Uuid>,
}

/// Enough for the messages whose fate is known before the loop hears that they
/// were kept.
const EARLY_FATES: usize = 8;

/// A sentence to speak.
struct Line {
    text: String,
    /// Who says it, in the voice it has once it is said; cctui itself has the
    /// user's.
    session: Option<String>,
    up: Option<Up>,
}

/// A line of a session that speaks up.
#[derive(Clone, Copy)]
struct Up {
    run: u64,
    /// Lines said once this one is; the first gives the name and is none.
    said: u32,
}

const NOT_DELIVERED: &str = "Your message was not delivered. You find it in the message field.";

fn not_counted(app: &str) -> String {
    format!(
        "That was said while a voice was still speaking, so it does not count for {app}. \
         Say it again once it is quiet."
    )
}

/// The echo of [`not_counted`] would have it said again, without end.
fn echoes_notice(text: &str) -> bool {
    echoes(text, &[not_counted("")])
}

/// The last lines given to the voice, whoever they are of.
type Aloud = Arc<Mutex<VecDeque<String>>>;
const ALOUD_LINES: usize = 40;

/// How long the first message after a spoken switch can be taken back.
const TAKE_BACK: Duration = Duration::from_secs(1);
/// What takes it back when said aloud.
const TAKE_BACK_WORDS: &[&str] = &["stop", "cancel", "no", "never mind", "wait", "annule", "non"];
/// Those of them that "I meant …" may follow.
const NOT_THERE: &[&str] = &["no", "wait", "non"];

/// What was heard and whom it went to, to see afterwards what went wrong. It
/// holds the user's words, so it is written only where someone turns this
/// target on, at `debug`.
const ROUTE_LOG: &str = "cctui_voice_route";

fn log_route(heard: &str, from: &str, to: &str, route: &Route) {
    let (outcome, asked) = match route {
        Route::Send { moved: false, .. } => ("message", ""),
        Route::Send { moved: true, .. } => ("switch and message", ""),
        Route::Moved => ("switch", ""),
        Route::TakenBack { .. } => ("taken back", ""),
        Route::Next => ("next answer", ""),
        Route::Say { line, understood: true } => ("answered", line.as_str()),
        Route::Say { line, .. } => ("asked", line.as_str()),
    };
    tracing::debug!(target: ROUTE_LOG, %heard, %from, %to, outcome, %asked, "heard");
}

/// A message on its way to `to`.
#[derive(Debug)]
struct Message {
    to: Option<String>,
    text: String,
    /// As in [`VoiceBackend::send_message`].
    own: bool,
    /// Utterances that are dealt with once it has left.
    utterances: u32,
}

/// One the user can still take back.
#[derive(Debug)]
struct Parked {
    message: Message,
    until: Instant,
}

fn at_desk<T>(desk: &SharedDesk, f: impl FnOnce(&mut Desk) -> T) -> T {
    f(&mut desk.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// A final assistant prose block and the sequence number of its stored event,
/// which tells the same block delivered again from a line said twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub content: String,
    pub seq: Option<i64>,
}

impl From<&str> for Block {
    fn from(content: &str) -> Self {
        Self { content: content.to_owned(), seq: None }
    }
}

/// A block's identity: its sequence number, else its text.
#[derive(Debug, PartialEq, Eq)]
enum BlockKey {
    Seq(i64),
    Text(String),
}

impl BlockKey {
    fn of(block: &Block) -> Self {
        block.seq.map_or_else(|| Self::Text(squash(&block.content)), Self::Seq)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Prefs {
    pub barge_in: bool,
    pub spoken_style: Option<SpokenStyle>,
    pub voice: Option<String>,
    pub language: Option<String>,
    /// How long a heard utterance waits for the next one to append to it
    /// before it is sent: the browser ends an utterance on a thinking pause.
    pub merge_grace: Duration,
    /// As in [`VoiceClientMsg::Mode`].
    pub commands: bool,
    /// As in [`VoiceClientMsg::Mode`].
    pub stop_words: Vec<StopWord>,
}

type SharedPrefs = Arc<Mutex<Prefs>>;
type SharedClaim = Arc<Mutex<Arc<Claim>>>;

fn claim_of(claim: &SharedClaim) -> Arc<Claim> {
    claim.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

const UTTERANCE_QUEUE: usize = 8;
/// The longest `peek`: five seconds of 16 kHz mono PCM16.
const PEEK_BYTES: usize = 160_000;
/// Further attempts at a chunk whose transcription failed.
const STT_RETRIES: usize = 2;
/// Before each of them: a service that restarts refuses at once.
const STT_PAUSES: [Duration; STT_RETRIES] = [Duration::from_millis(500), Duration::from_secs(2)];
/// Stands in a message for speech the service could not hear.
const GAP: &str = "[inaudible]";
const PART_MISSED: &str = "I missed a part of what you said.";
/// A stream quiet this long speaks what it has buffered.
const PAUSE_FLUSH: Duration = Duration::from_millis(700);
/// The default [`Prefs::merge_grace`] of a voice socket.
pub const MERGE_GRACE: Duration = Duration::from_millis(1500);

/// The grace after an utterance cut mid-sentence, in units of the usual one.
const UNFINISHED_GRACES: u32 = 2;

/// Longest a held message waits for the audio of speech that has started; a
/// browser sends a part of it before that.
const RESUMED_MAX: Duration = Duration::from_secs(35);

/// Whether an utterance stops mid-sentence. Speech models punctuate what they
/// hear as a finished sentence.
fn unfinished(text: &str) -> bool {
    let end = text.trim_end_matches(['"', '\'', '”', '’', '»', ')', ' ', '\u{a0}']);
    let last = end.trim_end_matches(['.', ',', '…']).rsplit(char::is_whitespace).next();
    let filler = last
        .is_some_and(|w| matches!(w.to_lowercase().as_str(), "uh" | "um" | "er" | "hmm" | "euh"));
    let closed = end.ends_with(['.', '?', '!', '。', '？', '！']) && !end.ends_with("...");
    !end.is_empty() && (filler || !closed)
}
/// The part cadence asked of the browser while utterances are heard live.
pub const STREAM_PART_MS: u32 = 320;
/// A live utterance whose final text takes longer is transcribed in batch.
const STREAM_FINAL_TIMEOUT: Duration = Duration::from_secs(15);

/// Milestones of the turn a spoken prompt started, for its time-to-first-audio
/// log line.
#[derive(Debug, Clone, Copy)]
struct Probe {
    sent: Instant,
    first_text: Option<(Instant, &'static str)>,
    first_sentence: Option<Instant>,
}

impl Probe {
    fn start() -> Self {
        Self { sent: Instant::now(), first_text: None, first_sentence: None }
    }
}

type SharedProbe = Arc<Mutex<Option<Probe>>>;

fn log_first_audio(p: &Probe) {
    let ms = |t: Instant| u64::try_from(t.duration_since(p.sent).as_millis()).unwrap_or(u64::MAX);
    let (first_text_ms, source) = p.first_text.map_or((None, "none"), |(t, s)| (Some(ms(t)), s));
    tracing::info!(
        ttfa_ms = ms(Instant::now()),
        first_text_ms,
        first_sentence_ms = p.first_sentence.map(ms),
        source,
        "voice: time to first audio"
    );
}

#[derive(Debug)]
struct Notice {
    generation: u64,
    busy: bool,
    /// Sentences this worker has finished.
    done: u64,
}

/// What a worker says its lines with.
struct Mouth<B> {
    backend: Arc<B>,
    prefs: SharedPrefs,
    probe: SharedProbe,
    out: mpsc::Sender<Outbound>,
    /// The last speaking up that is not to go on.
    hushed: watch::Receiver<u64>,
}

impl<B: VoiceBackend> Mouth<B> {
    /// Resolves once `line` is not to be said.
    async fn hushed(&self, line: &Line) {
        let mut hushed = self.hushed.clone();
        let Some(Up { run, .. }) = line.up else { return std::future::pending().await };
        if hushed.wait_for(|last| run <= *last).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    fn picked(&self) -> Option<String> {
        self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).voice.clone()
    }

    /// A voice of the session's own.
    fn voice_of(&self, session: &str) -> Option<String> {
        let desk = self.backend.desk()?;
        at_desk(&desk, |d| d.voice(session, self.picked().as_deref()))
    }
}

/// One synthesis worker: sentences queued in order, audio out as each is
/// ready. Dropping it aborts whatever was in flight.
struct Synth {
    tx: mpsc::Sender<Line>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Synth {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn spawn_synth<B: VoiceBackend>(
    mouth: Mouth<B>,
    notices: mpsc::UnboundedSender<Notice>,
    generation: u64,
) -> Synth {
    let (tx, mut rx) = mpsc::channel::<Line>(64);
    let task = tokio::spawn(
        async move {
            let mut n = 0u64;
            while let Some(line) = rx.recv().await {
                n += 1;
                let _ = notices.send(Notice { generation, busy: true, done: n - 1 });
                let line_id = format!("{generation}-{n}");
                tokio::select! {
                    biased;
                    () = mouth.hushed(&line) => {}
                    () = speak_one(&mouth, &line_id, &line) => {}
                }
                if rx.is_empty() {
                    let _ = notices.send(Notice { generation, busy: false, done: n });
                }
            }
        }
        .in_current_span(),
    );
    Synth { tx, task }
}

async fn speak_one<B: VoiceBackend>(mouth: &Mouth<B>, line_id: &str, line: &Line) {
    let Mouth { backend, probe, out, .. } = mouth;
    let text = line.text.as_str();
    let own = line.session.as_deref().and_then(|session| mouth.voice_of(session));
    let voice = own.clone().or_else(|| mouth.picked());
    let mut attempt = backend.synthesize(text, voice.as_deref()).await;
    if attempt.is_err() {
        attempt = backend.synthesize(text, voice.as_deref()).await;
    }
    let mut stream = match attempt {
        Ok(s) => s,
        Err(message) => {
            let _ = out.send(Outbound::Control(VoiceServerMsg::Error { message })).await;
            return;
        }
    };
    let several = backend.desk().is_some_and(|desk| at_desk(&desk, |d| d.several()));
    let start = VoiceServerMsg::SpeakStart {
        line_id: line_id.to_owned(),
        text: text.to_owned(),
        session_id: line.session.clone().filter(|_| several),
        voice: own,
        up: line.up.map(|up| up.said),
    };
    if out.send(Outbound::Control(start)).await.is_err() {
        return;
    }
    let first = probe.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
    if let Some(p) = first {
        log_first_audio(&p);
    }
    while let Some(chunk) = stream.next().await {
        let frame = match chunk {
            Ok(bytes) if bytes.is_empty() => continue,
            Ok(bytes) => Outbound::Audio(bytes),
            Err(message) => Outbound::Control(VoiceServerMsg::Error { message }),
        };
        if out.send(frame).await.is_err() {
            return;
        }
    }
    let _ =
        out.send(Outbound::Control(VoiceServerMsg::SpeakEnd { line_id: line_id.to_owned() })).await;
}

/// What became of an utterance. `Sending` comes before the prompt leaves,
/// so the loop counts it before the agent can answer.
#[derive(Debug)]
enum Heard {
    /// The user speaks with this session from now on; what to say of a message
    /// that was not sent because of it.
    Moved(Named, Option<String>),
    /// Tells the user something no session said.
    Say(String),
    Sending {
        to: Option<String>,
        message: String,
        own: bool,
    },
    /// How many utterances of the connection are dealt with, this one last.
    Sent(u32),
    /// As `Sent`, to a follow-up that is starting.
    Handed(u32),
    /// As `Sent`, but nobody has confirmed it yet.
    Kept(u32, Uuid),
    /// It went nowhere, and the user was told: it counts as `Sent` all the same.
    Failed(Option<u32>),
    /// As `Sent`, but there was nothing to send: it was a command.
    Done(u32),
    /// Nothing to send: no speech, or transcription failed. Counts as `Sent`.
    Idle(u32),
    /// The utterance is heard and waits for the next one to append to it.
    Held,
    /// A warm-up finished, loaded or not.
    Warm,
    /// Relayed by the loop so it follows the state the loop emits first.
    Transcript(String),
    /// A non-final chunk was heard, or there was nothing held to flush.
    Partial,
}

#[derive(Debug)]
enum Job {
    /// A chunk of the utterance being heard; `last` closes it.
    Hear {
        audio: Bytes,
        last: bool,
    },
    /// The utterance being heard is over with no more audio.
    End,
    /// As in [`VoiceClientMsg::Quiet`].
    Quiet(Vec<String>),
    /// Is it a command?
    Peek(Bytes),
    StopPeek(Bytes),
    /// Send the held utterances now.
    Flush,
    /// The user is talking again (`true`), maybe answering this session, or it
    /// was not speech.
    Resumed(bool, Option<String>),
    /// Speak with this session, picked by hand.
    Pick(String),
    /// Take the parked message back.
    Cancel,
    /// Its time is over.
    Unpark,
    /// The question asked is about this session.
    Answer(String),
    /// The user has heard a question of this session, with the desk's own at
    /// this time of asking.
    Overtaken(String, u64),
    Warm,
}

/// Transcribes utterances chunk by chunk, in arrival order, off the loop,
/// and sends each utterance once its last chunk is heard. It warms the model
/// before the first utterance and keeps it warm while idle. Its queue is
/// unbounded: audio is never dropped, and the loop must not wait on it while
/// it waits on the loop's `heard` queue. Dropping it aborts whatever was in
/// flight.
struct Listener {
    tx: mpsc::UnboundedSender<Job>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn spawn_listener<B: VoiceBackend>(
    backend: Arc<B>,
    prefs: SharedPrefs,
    claim: SharedClaim,
    out: mpsc::Sender<Outbound>,
    heard: mpsc::Sender<Heard>,
    attachments: Attachments,
    aloud: Aloud,
) -> Listener {
    let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
    let task = tokio::spawn(async move {
        let mut ear = Ear {
            backend,
            prefs,
            claim,
            out,
            heard,
            pending: String::new(),
            quiet: None,
            aloud,
            held: String::new(),
            own: true,
            hold_until: None,
            resumed: false,
            shown: String::new(),
            open: false,
            ended: 0,
            stopped: None,
            live: None,
            refused: false,
            told: (None, None),
            parked: None,
            attachments,
            overtaken: None,
        };
        let mut job = Job::Warm;
        loop {
            let outcome = match job {
                Job::Hear { audio, last } => ear.hear(audio, last).await,
                Job::End => ear.end().await,
                Job::Quiet(mut after) => {
                    after.drain(..after.len().saturating_sub(ALOUD_LINES));
                    ear.quiet = Some(after);
                    Heard::Partial
                }
                Job::Peek(audio) => ear.peek(audio).await,
                Job::StopPeek(audio) => ear.stop_peek(audio).await,
                Job::Flush => ear.flush().await,
                Job::Resumed(talking, to) => ear.resume(talking, to).await,
                Job::Pick(session) => ear.pick(&session).await,
                Job::Cancel => ear.cancel().await,
                Job::Unpark => ear.unpark().await,
                Job::Answer(session) => ear.answer(&session).await,
                Job::Overtaken(session, asking) => {
                    ear.overtaken = Some((session, asking));
                    Heard::Partial
                }
                Job::Warm => {
                    ear.refused = false;
                    ear.listen().await;
                    if let Err(err) = warm_up(&*ear.backend, &ear.prefs).await {
                        ear.error(format!("speech-to-text unavailable: {err}")).await;
                    }
                    Heard::Warm
                }
            };
            ear.overtake();
            if ear.heard.send(outcome).await.is_err() {
                break;
            }
            match ear.next_job(&mut rx).await {
                Some(next) => job = next,
                None => break,
            }
        }
    });
    Listener { tx, task }
}

fn language(prefs: &SharedPrefs) -> Option<String> {
    prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).language.clone()
}

async fn warm_up<B: VoiceBackend>(backend: &B, prefs: &SharedPrefs) -> Result<(), String> {
    let warmed = backend.warm_up(language(prefs).as_deref()).await;
    if let Err(err) = &warmed {
        tracing::debug!(%err, "voice: speech-to-text warm-up failed");
    }
    warmed
}

/// An utterance heard live, with its audio so far for the batch fallback.
struct Live {
    /// `None` once the stream failed.
    stream: Option<SttStream>,
    audio: BytesMut,
    /// Final text the service sent before the utterance ended.
    said: String,
}

fn joined(said: &str, text: &str) -> String {
    match (said.is_empty(), text.is_empty()) {
        (true, _) => text.to_owned(),
        (_, true) => said.to_owned(),
        _ => format!("{said} {text}"),
    }
}

async fn live_event(live: &mut Option<Live>) -> Option<Result<SttEvent, SpeechError>> {
    match live.as_mut().and_then(|l| l.stream.as_mut()) {
        Some(stream) => stream.event().await,
        None => std::future::pending().await,
    }
}

/// The listener's side of one utterance: the text of its chunks heard so
/// far, sent as one message when the last chunk is in. When the model
/// streams, the utterance is heard live over one stream instead.
#[allow(clippy::struct_excessive_bools)]
struct Ear<B> {
    backend: Arc<B>,
    prefs: SharedPrefs,
    claim: SharedClaim,
    out: mpsc::Sender<Outbound>,
    heard: mpsc::Sender<Heard>,
    pending: String,
    /// The page's word that nothing was read over the utterance, and what was
    /// read before it.
    quiet: Option<Vec<String>>,
    aloud: Aloud,
    /// Utterances heard and not sent yet, waiting until `hold_until` for
    /// the next one to append to them.
    held: String,
    /// All of `held` is surely the user's.
    own: bool,
    hold_until: Option<Instant>,
    /// The user is talking again and their audio has not come yet.
    resumed: bool,
    /// The transcript last relayed for the utterance.
    shown: String,
    /// An utterance is being heard.
    open: bool,
    /// Utterances that ended on this connection.
    ended: u32,
    /// The stop word the browser was told of since the user began to talk.
    stopped: Option<String>,
    live: Option<Live>,
    /// The service refused to stream the current language.
    refused: bool,
    /// The part cadence last asked of the browser: live and batch.
    told: (Option<u32>, Option<u32>),
    parked: Option<Parked>,
    attachments: Attachments,
    /// As in [`Job::Overtaken`], until the desk may know.
    overtaken: Option<(String, u64)>,
}

impl<B: VoiceBackend> Ear<B> {
    /// What the user says, or has said and is not yet dealt with, was begun
    /// before they heard the session's question: it may answer the desk's.
    fn overtake(&mut self) {
        if self.open || self.resumed || self.hold_until.is_some() {
            return;
        }
        let (Some((session, asking)), Some(desk)) = (self.overtaken.take(), self.backend.desk())
        else {
            return;
        };
        at_desk(&desk, |d| {
            if d.asking() == Some(asking) {
                d.overtaken(&session);
            }
        });
    }

    /// Waits for the next job, relaying the live utterance meanwhile and
    /// warming the model every [`VoiceBackend::keepalive`] of silence.
    async fn next_job(&mut self, rx: &mut mpsc::UnboundedReceiver<Job>) -> Option<Job> {
        loop {
            let rest = self.backend.keepalive(language(&self.prefs).as_deref());
            let extra = if self.resumed { RESUMED_MAX } else { Duration::ZERO };
            let hold = self.hold_until.map(|at| at + extra);
            // Someone who starts to talk may be about to take it back.
            // What they have said waits for more, and may take it back too.
            let heard_out = !self.open && self.hold_until.is_none();
            let parked = self.parked.as_ref().map(|p| p.until + extra).filter(|_| heard_out);
            tokio::select! {
                biased;
                next = rx.recv() => return next,
                () = sleep_until(parked.unwrap_or_else(Instant::now)), if parked.is_some() => {
                    return Some(Job::Unpark);
                }
                () = sleep_until(hold.unwrap_or_else(Instant::now)), if hold.is_some() => {
                    return Some(Job::Flush);
                }
                event = live_event(&mut self.live) => self.live_event(event).await,
                () = tokio::time::sleep(rest) => {
                    let _ = warm_up(&*self.backend, &self.prefs).await;
                }
            }
        }
    }

    async fn hear(&mut self, audio: Bytes, last: bool) -> Heard {
        if !self.open {
            self.open = true;
            self.hold_until = None;
            self.resumed = false;
            self.go_live().await;
        }
        if let Some(live) = &mut self.live {
            live.audio.extend_from_slice(&audio);
            if let Some(stream) = &live.stream {
                stream.send_audio(&audio);
            }
        } else {
            self.hear_chunk(audio).await;
        }
        if last {
            return self.end().await;
        }
        self.quiet = None;
        Heard::Partial
    }

    async fn hear_chunk(&mut self, audio: Bytes) {
        match self.transcribe(audio).await {
            Ok(text) if !text.is_empty() => {
                if !self.pending.is_empty() {
                    self.pending.push(' ');
                }
                self.pending.push_str(&text);
                self.show(self.pending.clone()).await;
            }
            Ok(_) => {}
            Err(message) => {
                self.pending = joined(&self.pending, GAP);
                self.error(message).await;
            }
        }
    }

    /// Relays `text`, the utterance heard so far, after the held ones.
    async fn show(&mut self, text: String) {
        if text.is_empty() || text == self.shown {
            return;
        }
        let full = joined(&self.held, &text);
        let command = self.mutes(&text) || self.stops(&text);
        self.shown = text;
        if command {
            return;
        }
        let _ = self.heard.send(Heard::Transcript(full)).await;
    }

    /// Neither an error nor what was heard is told: it was said to nobody. No
    /// span or log line may show it either.
    async fn peek(&self, audio: Bytes) -> Heard {
        let language = language(&self.prefs);
        if audio.len() <= PEEK_BYTES
            && let Ok(text) = self.backend.peek(audio, language.as_deref()).await
            && let Some(command) = crate::command::of(&text)
        {
            self.command(command).await;
        }
        Heard::Partial
    }

    /// The same for what was said over a reply.
    async fn stop_peek(&mut self, audio: Bytes) -> Heard {
        let language = language(&self.prefs);
        if audio.len() <= PEEK_BYTES
            && let Ok(text) = self.backend.peek(audio, language.as_deref()).await
        {
            if let Some(word) = self.stop_word(&text) {
                self.stopped = Some(word.clone());
                self.backend.said_stop(&word).await;
                let _ = self.out.send(Outbound::Control(VoiceServerMsg::Stop { word })).await;
            } else {
                self.said_over(&text).await;
            }
        }
        Heard::Partial
    }

    /// The user hears that an order given over a reply was none, unless it comes
    /// as a message too, which says so itself.
    async fn said_over(&self, text: &str) {
        let read: Vec<String> = {
            let aloud = self.aloud.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            aloud.iter().cloned().collect()
        };
        let lost = self.backend.said_over(text).await;
        let comes = self.open || self.resumed || self.hold_until.is_some();
        if let Some(app) = lost.filter(|_| !comes && !echoes(text, &read)) {
            let _ = self.heard.send(Heard::Say(not_counted(&app))).await;
        }
    }

    fn stop_word(&self, text: &str) -> Option<String> {
        let prefs = self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::command::stop(text, &prefs.stop_words).map(str::to_owned)
    }

    /// The utterance is the stop word that was just told, also recorded because
    /// it was loud enough to talk over the reply.
    fn stops(&self, text: &str) -> bool {
        self.stopped.is_some() && self.stop_word(text).is_some()
    }

    async fn command(&self, command: VoiceCommand) {
        let _ = self.out.send(Outbound::Control(VoiceServerMsg::Command { command })).await;
    }

    fn mutes(&self, text: &str) -> bool {
        self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).commands
            && crate::command::of(text) == Some(VoiceCommand::Mute)
    }

    /// Opens a live stream for the utterance starting, when the model
    /// streams; a stream that fails to open leaves the utterance to batch.
    async fn go_live(&mut self) {
        self.live = None;
        let language = language(&self.prefs);
        if self.refused || !self.backend.streams(language.as_deref()) {
            return;
        }
        let stream = match self.backend.stream(language.as_deref()).await {
            Ok(stream) => Some(stream),
            Err(err) => {
                self.stream_failed(&err).await;
                None
            }
        };
        self.live = Some(Live { stream, audio: BytesMut::new(), said: String::new() });
    }

    async fn live_event(&mut self, event: Option<Result<SttEvent, SpeechError>>) {
        match event {
            Some(Ok(SttEvent::Partial(text))) => {
                let said = self.live.as_ref().map(|l| l.said.as_str()).unwrap_or_default();
                let text = joined(said, text.trim());
                self.show(text).await;
            }
            Some(Ok(SttEvent::Final(text))) => {
                if let Some(live) = &mut self.live {
                    live.said = joined(&live.said, text.trim());
                }
            }
            Some(Err(err)) => {
                if let Some(live) = &mut self.live {
                    live.stream = None;
                }
                self.stream_failed(&err).await;
            }
            None => {
                if let Some(live) = &mut self.live {
                    live.stream = None;
                }
            }
        }
    }

    async fn stream_failed(&mut self, err: &SpeechError) {
        tracing::debug!(%err, "voice: live transcription failed, hearing in batch");
        if err.refuses_streaming() {
            self.refused = true;
            self.listen().await;
        }
    }

    /// Tells the browser the part cadence the current model wants.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn listen(&mut self) {
        let language = language(&self.prefs);
        let streams = !self.refused && self.backend.streams(language.as_deref());
        let told = (streams.then_some(STREAM_PART_MS), self.backend.min_part_ms());
        if told != self.told {
            self.told = told;
            let (part_ms, min_part_ms) = told;
            let msg = VoiceServerMsg::Listen { part_ms, min_part_ms };
            let _ = self.out.send(Outbound::Control(msg)).await;
        }
    }

    /// The utterance is over: its live final text, or its audio heard in
    /// batch when the stream failed, then the message, held first for the
    /// merge grace.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn end(&mut self) -> Heard {
        self.open = false;
        self.ended += 1;
        let quiet = self.quiet.take();
        if let Some(live) = self.live.take() {
            match self.live_final(live.stream, &live.said).await {
                Some(text) => {
                    self.pending = if text.is_empty() { self.shown.clone() } else { text };
                    self.show(self.pending.clone()).await;
                }
                None => {
                    for chunk in split_utterance(&live.audio.freeze(), MAX_CHUNK_BYTES) {
                        self.hear_chunk(chunk).await;
                    }
                }
            }
        }
        self.shown.clear();
        let mut text = std::mem::take(&mut self.pending);
        if text.contains(GAP) {
            if text.replace(GAP, "").trim().is_empty() {
                text.clear();
            } else {
                let _ = self.heard.send(Heard::Say(PART_MISSED.to_owned())).await;
            }
        }
        let mutes = self.mutes(&text);
        let stops = self.stops(&text);
        self.stopped = None;
        if mutes {
            self.command(VoiceCommand::Mute).await;
        }
        if mutes || stops {
            if !self.held.is_empty() {
                return self.finish().await;
            }
            self.answers_nobody();
            return self.settled(claim_of(&self.claim), true).await;
        }
        // At once: the message may wait for more words, or for an answer.
        if let Some(word) = crate::command::waits(&text) {
            self.backend.said_stop(word).await;
        }
        if !text.is_empty() {
            let own = quiet.is_some_and(|read| !echoes(&text, &read));
            self.own = own && (self.own || self.held.is_empty());
        }
        self.held = joined(&self.held, &text);
        let grace =
            self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).merge_grace;
        if self.held.is_empty() || grace.is_zero() {
            return self.finish().await;
        }
        self.hold_until = Some(Instant::now() + self.hold(grace));
        Heard::Held
    }

    fn hold(&self, grace: Duration) -> Duration {
        if unfinished(&self.held) { grace * UNFINISHED_GRACES } else { grace }
    }

    /// Speech started: the held utterances wait for it. If it turns out not to
    /// be speech, their grace starts over. Speech that answers another session
    /// than they do does not join them.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn resume(&mut self, talking: bool, to: Option<String>) -> Heard {
        if let Some(desk) = self.backend.desk() {
            let to = match to {
                Some(id) => Some(self.present(&desk, id).await),
                None => None,
            };
            if let Some(to) = &to
                && self.hold_until.is_some()
                && at_desk(&desk, |d| !d.answers(to))
            {
                let before = self.finish().await;
                let _ = self.heard.send(before).await;
            }
            // Without a session named, speech that goes on keeps the one it has.
            if to.is_some() || (self.held.is_empty() && !self.open) {
                at_desk(&desk, |d| d.answering(to));
            }
        }
        self.resumed = talking;
        // One that never came to its end leaves no mark for the next.
        self.quiet = None;
        if talking {
            self.stopped = None;
        }
        if !talking && self.hold_until.is_some() {
            let grace =
                self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).merge_grace;
            self.hold_until = Some(Instant::now() + self.hold(grace));
        }
        Heard::Partial
    }

    /// Who goes on for `session`, should it have been followed up meanwhile.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn present(&self, desk: &SharedDesk, session: String) -> String {
        if at_desk(desk, |d| d.called(&session).is_some()) {
            return session;
        }
        self.backend.heir(&session).await.map_or(session, |heir| heir.to.id)
    }

    /// Sends the held utterances, if any are waiting.
    async fn flush(&mut self) -> Heard {
        if self.hold_until.is_none() { Heard::Partial } else { self.finish().await }
    }

    /// Closes the live utterance and waits for its final text, after `said`.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn live_final(&mut self, stream: Option<SttStream>, said: &str) -> Option<String> {
        let mut stream = stream?;
        stream.end();
        let deadline = tokio::time::sleep(STREAM_FINAL_TIMEOUT);
        tokio::pin!(deadline);
        loop {
            let event = tokio::select! {
                event = stream.event() => event,
                () = &mut deadline => {
                    tracing::debug!("voice: live transcription final timed out");
                    return None;
                }
            };
            match event {
                Some(Ok(SttEvent::Partial(text))) => self.show(joined(said, text.trim())).await,
                Some(Ok(SttEvent::Final(text))) => return Some(joined(said, text.trim())),
                Some(Err(err)) => {
                    self.stream_failed(&err).await;
                    return None;
                }
                None => return None,
            }
        }
    }

    /// Up to [`STT_RETRIES`] more attempts, so one failed chunk does not
    /// lose the utterance.
    async fn transcribe(&self, audio: Bytes) -> Result<String, String> {
        let language = language(&self.prefs);
        let mut attempt = 0;
        loop {
            match self.backend.transcribe(audio.clone(), language.as_deref()).await {
                Ok(text) => return Ok(text.trim().to_owned()),
                Err(message) if attempt >= STT_RETRIES => return Err(message),
                Err(err) => {
                    tokio::time::sleep(STT_PAUSES[attempt]).await;
                    attempt += 1;
                    tracing::debug!(%err, attempt, "voice: transcription retried");
                }
            }
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn finish(&mut self) -> Heard {
        self.hold_until = None;
        self.resumed = false;
        let text = std::mem::take(&mut self.held);
        let claim = claim_of(&self.claim);
        if text.is_empty() {
            self.answers_nobody();
            return self.settled(claim, false).await;
        }
        if let Some(Parked { message, .. }) = self.parked.take() {
            let said = text.to_lowercase();
            let said = said.trim_matches(|c: char| !c.is_alphanumeric());
            if TAKE_BACK_WORDS.contains(&said) {
                tracing::debug!(target: ROUTE_LOG, heard = %said, "taken back in time");
                self.answers_nobody();
                if NOT_THERE.contains(&said) {
                    self.held_back();
                } else {
                    self.unsent();
                }
                return self.settled(claim, true).await;
            }
            let first = self.deliver(message).await;
            let _ = self.heard.send(first).await;
        }
        let asked =
            self.backend.desk().is_some_and(|desk| at_desk(&desk, |d| d.asking()).is_some());
        match self.direct(text.clone()).await {
            Ok((to, words, moved)) => {
                // What was said before and is sent only now, after a question, is
                // not followed back to how it was heard.
                let own = self.own && !asked && text.contains(&words);
                let message = Message { to, text: words, own, utterances: self.ended };
                if moved { self.park(message).await } else { self.deliver(message).await }
            }
            Err(understood) => self.settled(claim, understood).await,
        }
    }

    /// What was to answer a session came to nothing: the next message does not.
    fn answers_nobody(&self) {
        if let Some(desk) = self.backend.desk() {
            at_desk(&desk, |d| d.answering(None));
        }
    }

    /// The parked message goes nowhere, so there is nothing to correct.
    fn unsent(&self) {
        if let Some(desk) = self.backend.desk() {
            at_desk(&desk, Desk::unsent);
        }
    }

    /// The parked message did not go where it was to, and may go elsewhere.
    fn held_back(&self) {
        if let Some(desk) = self.backend.desk() {
            at_desk(&desk, Desk::held_back);
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn park(&mut self, message: Message) -> Heard {
        let hold = VoiceServerMsg::Hold {
            text: message.text.clone(),
            session_id: message.to.clone().unwrap_or_default(),
            ms: u32::try_from(TAKE_BACK.as_millis()).unwrap_or_default(),
        };
        let _ = self.out.send(Outbound::Control(hold)).await;
        self.parked = Some(Parked { message, until: Instant::now() + TAKE_BACK });
        Heard::Held
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn unpark(&mut self) -> Heard {
        match self.parked.take() {
            Some(parked) => self.deliver(parked.message).await,
            None => Heard::Partial,
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn cancel(&mut self) -> Heard {
        let asked = self.backend.desk().is_some_and(|desk| at_desk(&desk, Desk::forget));
        let parked = self.parked.take().is_some();
        if parked {
            self.unsent();
        } else if !asked {
            return Heard::Partial;
        }
        tracing::debug!(target: ROUTE_LOG, asked, "cancelled by hand");
        self.settled(claim_of(&self.claim), true).await
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn answer(&self, session: &str) -> Heard {
        let Some(desk) = self.backend.desk() else { return Heard::Partial };
        let Some(route) = at_desk(&desk, |d| d.choose(session)) else { return Heard::Partial };
        tracing::debug!(target: ROUTE_LOG, to = %at_desk(&desk, |d| d.focus().name.clone()), "answered by hand");
        match self.follow_route(&desk, route).await {
            Ok((to, text, _)) => {
                self.deliver(Message { to, text, own: false, utterances: self.ended }).await
            }
            Err(understood) => self.settled(claim_of(&self.claim), understood).await,
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn deliver(&self, message: Message) -> Heard {
        let Message { to, text, own, utterances } = message;
        let claim = claim_of(&self.claim);
        let style =
            self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).spoken_style;
        let named = to.clone();
        let to = match to {
            Some(to) => Some(self.backend.heir(&to).await.map_or(to, |heir| heir.to.id)),
            None => None,
        };
        let (session_id, words) = (to.clone().unwrap_or_default(), text.clone());
        let taken = self.attachments.ready(&[named, to.clone()]).await;
        let text = taken.as_ref().map_or_else(|| text.clone(), |t| t.with(&text));
        let message = spoken_prompt(&text, style);
        let whole = message.clone();
        let _ =
            self.heard.send(Heard::Sending { to: to.clone(), message: message.clone(), own }).await;
        let lost = if own || echoes_notice(&words) {
            None
        } else {
            self.backend.lost_on(to.as_deref(), &message).await
        };
        let backend = self.backend.clone();
        let left = Arc::new(OnceLock::new());
        let told = left.clone();
        let send = async move {
            let _ = told.set(backend.send_message(to, message, own).await?);
            Ok(())
        };
        let dealt = claim.clone().deal(utterances, send).await;
        if let (Some(Ok(())), Some(taken)) = (&dealt, taken) {
            self.attachments.gone(&taken.id);
            let attached = VoiceServerMsg::Attached { id: taken.id };
            let _ = self.out.send(Outbound::Control(attached)).await;
        }
        if matches!(dealt, Some(Ok(())))
            && let Some((id, instruction)) = left.get().copied().and_then(Delivery::kept)
        {
            let session_id = session_id.clone();
            let handed = OnItsWay { session_id, id, text: whole, instruction };
            let _ = self.out.send(Outbound::Control(handed.into())).await;
        }
        if matches!(dealt, Some(Ok(())))
            && let Some(app) = lost
        {
            let _ = self.heard.send(Heard::Say(not_counted(&app))).await;
        }
        match dealt {
            Some(Ok(())) => match left.get() {
                Some(Delivery::Handed { .. }) => Heard::Handed(utterances),
                Some(Delivery::Kept(id)) => Heard::Kept(utterances, *id),
                Some(Delivery::Sent) | None => Heard::Sent(utterances),
            },
            Some(Err(message)) => {
                self.error(message).await;
                let lost = VoiceServerMsg::Undelivered { session_id, text: words, turn_id: None };
                let _ = self.out.send(Outbound::Control(lost)).await;
                let _ = self.heard.send(Heard::Say(NOT_DELIVERED.to_owned())).await;
                // The user has the words back: said again, they would go out twice.
                let nothing = async { Ok::<(), String>(()) };
                let dealt = claim.deal(utterances, nothing).await;
                Heard::Failed(dealt.map(|_| utterances))
            }
            None => Heard::Failed(None),
        }
    }

    /// Who `text` goes to, what of it, and whether calling them moved there.
    /// When it was for no session, whether it made sense.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn direct(&self, text: String) -> Result<(Option<String>, String, bool), bool> {
        let Some(desk) = self.backend.desk() else { return Ok((None, text, false)) };
        if !at_desk(&desk, |d| d.several()) {
            if let Some(line) = at_desk(&desk, Desk::astray) {
                let _ = self.heard.send(Heard::Say(line)).await;
                return Err(false);
            }
            return Ok((Some(at_desk(&desk, |d| d.focus().id.clone())), text, false));
        }
        let roster = self.named(&desk).await;
        if at_desk(&desk, |d| d.wants_open(&text)) {
            let open = self.backend.roster().await;
            at_desk(&desk, |d| d.set_open(open));
        }
        let route = at_desk(&desk, |d| {
            if !roster.is_empty() {
                d.set_roster(roster);
            }
            let from = d.focus().name.clone();
            let route = d.route(&text);
            log_route(&text, &from, &d.focus().name, &route);
            route
        });
        self.follow_route(&desk, route).await
    }

    /// The sessions a name can mean, when the user has not said which.
    async fn named(&self, desk: &SharedDesk) -> Vec<Named> {
        if at_desk(desk, |d| d.fixed()) { Vec::new() } else { self.backend.roster().await }
    }

    /// Tells the browser too, which offers the sessions to tap.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn ask(&self, desk: &SharedDesk, line: String) {
        if at_desk(desk, |d| d.fixed())
            && let Some((text, sessions)) = at_desk(desk, |d| d.asked())
        {
            let _ = self.out.send(Outbound::Control(VoiceServerMsg::Ask { text, sessions })).await;
        }
        let _ = self.heard.send(Heard::Say(line)).await;
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn follow_route(
        &self,
        desk: &SharedDesk,
        route: Route,
    ) -> Result<(Option<String>, String, bool), bool> {
        let mut called = false;
        let text = match route {
            Route::Send { text, moved } => {
                if moved {
                    self.moved(desk).await;
                    called = at_desk(desk, |d| d.fixed());
                }
                Some(text)
            }
            Route::Moved => {
                self.moved(desk).await;
                None
            }
            Route::TakenBack { from, note, text } => {
                if let Err(message) = self.backend.send_message(Some(from), note, false).await {
                    self.error(message).await;
                }
                self.moved(desk).await;
                Some(text)
            }
            Route::Say { line, understood } => {
                self.ask(desk, line).await;
                return Err(understood);
            }
            Route::Next => {
                at_desk(desk, Desk::next_waiting);
                self.moved(desk).await;
                None
            }
        };
        if let Some(note) = at_desk(desk, Desk::note) {
            let _ = self.heard.send(Heard::Say(note)).await;
        }
        let text = text.ok_or(true)?;
        let focus = at_desk(desk, |d| d.focus().id.clone());
        let open = self.backend.open_prompt(&focus).await;
        let hold = at_desk(desk, |d| d.hold(&text, open));
        if let Some(line) = hold {
            self.ask(desk, line).await;
            return Err(false);
        }
        Ok((Some(focus), text, called))
    }

    /// What was said before goes to the session it was said to.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn pick(&mut self, session: &str) -> Heard {
        let parked = self.unpark().await;
        let _ = self.heard.send(parked).await;
        let before = self.flush().await;
        let _ = self.heard.send(before).await;
        if let Some(desk) = self.backend.desk() {
            let roster = self.named(&desk).await;
            let picked = at_desk(&desk, |d| {
                if !roster.is_empty() {
                    d.set_roster(roster);
                }
                d.pick(session)
            });
            if picked {
                self.moved(&desk).await;
            }
        }
        Heard::Partial
    }

    async fn moved(&self, desk: &SharedDesk) {
        let (to, note) = at_desk(desk, |d| (d.focus().clone(), d.note()));
        self.backend.follow(to.id.clone()).await;
        // Shown before anything is sent there.
        let (session_id, name) = (to.id.clone(), to.name.clone());
        let _ = self
            .out
            .send(Outbound::Control(VoiceServerMsg::Session { session_id, name, follows: false }))
            .await;
        let _ = self.heard.send(Heard::Moved(to, note)).await;
    }

    /// What was said is dealt with and no message left.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn settled(&self, claim: Arc<Claim>, understood: bool) -> Heard {
        let nothing = async { Ok::<(), String>(()) };
        let _ = claim.deal(self.ended, nothing).await;
        if understood { Heard::Done(self.ended) } else { Heard::Idle(self.ended) }
    }

    async fn error(&self, message: String) {
        let _ = self.out.send(Outbound::Control(VoiceServerMsg::Error { message })).await;
    }
}

/// Numbers the session's turns as the bus shows them, so a cut turn's
/// leftovers are told apart from the next turn.
///
/// A turn opens at its prompt echo or its first text and closes at its
/// `TurnEnd`; either marker alone moves on, as adapters do not all emit both.
#[derive(Debug, Default)]
struct Turns {
    current: u64,
    open: bool,
    /// Prompts sent whose turn has not opened yet.
    pending: u64,
    /// Turns below this id were cut by a barge-in.
    cut_below: u64,
}

impl Turns {
    const fn sent(&mut self) {
        self.pending += 1;
    }

    const fn unsent(&mut self) {
        self.pending = self.pending.saturating_sub(1);
    }

    const fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.pending = self.pending.saturating_sub(1);
        }
    }

    /// A prompt echo inside an open turn starts the next one.
    const fn start(&mut self) -> u64 {
        if self.open {
            self.current += 1;
            self.open = false;
        }
        self.open();
        self.current
    }

    const fn text(&mut self) -> u64 {
        self.open();
        self.current
    }

    const fn end(&mut self) -> u64 {
        let id = self.current;
        self.current += 1;
        self.open = false;
        id
    }

    /// Cuts the open turn and every prompt already sent.
    fn cut(&mut self) {
        self.cut_below = self.current + u64::from(self.open) + self.pending;
    }

    /// Cuts the open turn only: a prompt already sent keeps its reply.
    fn cut_open(&mut self) {
        self.cut_below = self.cut_below.max(self.current + u64::from(self.open));
    }

    const fn is_cut(&self, id: u64) -> bool {
        id < self.cut_below
    }
}

/// Utterances handed to the listener and not yet reported back.
#[derive(Debug, Default)]
struct Hearing {
    count: usize,
    /// The current utterance still has parts to come.
    open: bool,
}

impl Hearing {
    const fn done(&mut self) {
        self.count = self.count.saturating_sub(1);
    }
}

#[allow(clippy::struct_excessive_bools)]
struct Engine<B: VoiceBackend> {
    desk: Option<SharedDesk>,
    /// The session of the desk this loop reads out; the rest wait.
    focus: Option<String>,
    /// Continues the session in focus, from the next pause on.
    heir: Option<Heir>,
    unanswered: Option<Unanswered>,
    /// Messages nobody has confirmed yet, and those confirmed before the loop
    /// knew of them.
    kept: Vec<Uuid>,
    early: Vec<(Uuid, String)>,
    /// Utterances of this connection that are dealt with.
    dealt: u32,
    /// Whose waiting answers the browser knows of.
    waiting: Vec<String>,
    /// It still shows what waited on the connection before.
    waiting_stale: bool,
    /// The user has heard that a follow-up is starting.
    starting: bool,
    backend: Arc<B>,
    prefs: SharedPrefs,
    claim: SharedClaim,
    out: mpsc::Sender<Outbound>,
    /// Unbounded: the worker must never wait on the loop while the loop
    /// waits on the worker's sentence queue.
    notice_tx: mpsc::UnboundedSender<Notice>,
    synth: Synth,
    /// Sentences handed to `synth`, and how many of them it has finished.
    queued: u64,
    done: u64,
    /// The same sentences, `None` for those of nobody or another session.
    lines: Vec<Option<String>>,
    /// How many of them were there when the user's last message left.
    answered_before: usize,
    /// Those from here on come after the desk's open question, at this time of
    /// asking.
    asked: Option<(u64, u64)>,
    /// The page tells which lines the user has heard.
    plays: bool,
    /// While this device may speak.
    floor: Option<Floor>,
    /// The one its page named, until the user ends it.
    conversation: Option<String>,
    /// Another device speaks, or voice is over here: only delivers.
    mute: bool,
    leaving: Option<Leaving>,
    /// The page is to be gone by then, or has said that its call is over.
    cut_at: Option<Instant>,
    /// Streamed text belongs to a block another device has begun to read.
    behind: bool,
    behind_until: Option<Instant>,
    listener: Listener,
    aloud: Aloud,
    attachments: Attachments,
    hearing: Hearing,
    generation: u64,
    /// Times a session spoke up, and up to which one it was stopped.
    ups: u64,
    hushed: watch::Sender<u64>,
    probe: SharedProbe,
    sentences: SentenceBuffer,
    /// Streamed text no final block has accounted for yet, so a block is not
    /// read twice.
    streamed: String,
    /// `streamed` as the last turn end left it: claude-code's `Stop` hook can
    /// end the turn before its final block arrives.
    ended: String,
    /// Block text spoken before its deltas arrived, so they are not spoken
    /// again.
    ahead: String,
    /// The block the last delta belonged to.
    delta_item: Option<String>,
    /// Final blocks read since the last prompt, so one delivered again is not
    /// read again.
    blocks: Vec<BlockKey>,
    /// Lines of this reply the connection before this one read out.
    heard: String,
    /// When a quiet stream speaks its buffered tail.
    pause_at: Option<Instant>,
    turn_active: bool,
    /// So is one that nobody here saw begin.
    under_way: bool,
    speaking: bool,
    /// A warm-up is in flight.
    warming: bool,
    turns: Turns,
    main: MainThread,
    state: Option<VoiceState>,
}

impl<B: VoiceBackend> Engine<B> {
    fn new(
        backend: Arc<B>,
        prefs: Prefs,
        out: mpsc::Sender<Outbound>,
        notice_tx: mpsc::UnboundedSender<Notice>,
        heard_tx: mpsc::Sender<Heard>,
    ) -> Self {
        let prefs = Arc::new(Mutex::new(prefs));
        let probe = SharedProbe::default();
        let hushed = watch::Sender::new(0);
        let mouth = Mouth {
            backend: backend.clone(),
            prefs: prefs.clone(),
            probe: probe.clone(),
            out: out.clone(),
            hushed: hushed.subscribe(),
        };
        let synth = spawn_synth(mouth, notice_tx.clone(), 1);
        let claim: SharedClaim = Arc::new(Mutex::new(Arc::new(Claim::alone())));
        let attachments = Attachments::default();
        let aloud = Aloud::default();
        let listener = spawn_listener(
            backend.clone(),
            prefs.clone(),
            claim.clone(),
            out.clone(),
            heard_tx,
            attachments.clone(),
            aloud.clone(),
        );
        let desk = backend.desk();
        let focus = desk.as_ref().map(|desk| at_desk(desk, |d| d.focus().id.clone()));
        Self {
            desk,
            focus,
            heir: None,
            unanswered: None,
            kept: Vec::new(),
            early: Vec::new(),
            dealt: 0,
            starting: false,
            waiting: Vec::new(),
            waiting_stale: false,
            backend,
            prefs,
            claim,
            out,
            notice_tx,
            synth,
            queued: 0,
            done: 0,
            lines: Vec::new(),
            answered_before: 0,
            asked: None,
            plays: false,
            floor: None,
            conversation: None,
            mute: false,
            leaving: None,
            cut_at: None,
            behind: false,
            behind_until: None,
            listener,
            aloud,
            attachments,
            hearing: Hearing::default(),
            generation: 1,
            ups: 0,
            hushed,
            probe,
            sentences: SentenceBuffer::default(),
            streamed: String::new(),
            ended: String::new(),
            ahead: String::new(),
            delta_item: None,
            blocks: Vec::new(),
            heard: String::new(),
            pause_at: None,
            turn_active: false,
            under_way: false,
            speaking: false,
            warming: true,
            turns: Turns::default(),
            main: MainThread::default(),
            state: None,
        }
    }

    async fn send(&self, msg: VoiceServerMsg) -> bool {
        self.out.send(Outbound::Control(msg)).await.is_ok()
    }

    async fn emit_state(&mut self) {
        let next = if self.speaking {
            VoiceState::Speaking
        } else if self.turn_active {
            VoiceState::Thinking
        } else if self.warming {
            VoiceState::Warming
        } else if self.hearing.count > usize::from(self.hearing.open) {
            VoiceState::Thinking
        } else {
            VoiceState::Listening
        };
        if self.state != Some(next) {
            self.state = Some(next);
            self.send(VoiceServerMsg::State { state: next }).await;
        }
    }

    /// `audio` continues the utterance being heard, or opens one; `last`
    /// closes it. Audio over the chunk cap is split so none of it is lost.
    /// A reply being spoken goes on: the browser barges in with an
    /// `interrupt` when the user talks over it, and audio landing meanwhile
    /// was spoken before the reply started.
    async fn utterance(&mut self, audio: Bytes, last: bool) {
        if !self.hearing.open {
            self.hearing.count += 1;
        }
        self.hearing.open = !last;
        let chunks = split_utterance(&audio, MAX_CHUNK_BYTES);
        let count = chunks.len();
        for (i, chunk) in chunks.into_iter().enumerate() {
            let job = Job::Hear { audio: chunk, last: last && i + 1 == count };
            if self.listener.tx.send(job).is_err() {
                break;
            }
        }
        if last && count == 0 {
            let _ = self.listener.tx.send(Job::End);
        }
        self.emit_state().await;
    }

    async fn utterance_end(&mut self) {
        // One without audio stands for words the page had to give up: it counts.
        if !self.hearing.open {
            self.hearing.count += 1;
        }
        self.hearing.open = false;
        let _ = self.listener.tx.send(Job::End);
        self.emit_state().await;
    }

    async fn heard(&mut self, heard: Heard) {
        match heard {
            Heard::Transcript(text) => {
                self.send(VoiceServerMsg::Transcript { text }).await;
                return;
            }
            Heard::Moved(to, note) => {
                self.move_to(to, note).await;
                return;
            }
            Heard::Say(line) => {
                self.say(&line, None).await;
                let asking = self.desk.as_ref().and_then(|d| at_desk(d, |d| d.asking()));
                self.asked = asking.map(|asking| (self.queued, asking));
                return;
            }
            Heard::Sending { to, message, own } => {
                self.unanswered = to.map(|to| Unanswered {
                    to,
                    message: message.clone(),
                    own,
                    sent: false,
                    handed: false,
                    kept: None,
                });
                *self.probe() = Some(Probe::start());
                self.turns.sent();
                self.turn_active = true;
                self.blocks.clear();
                self.heard.clear();
                self.answered_before = self.lines.len();
                self.caught_up();
                self.main.new_turn();
                let ready = self.main.prompt(&message);
                self.play(ready).await;
            }
            Heard::Sent(utterances) => {
                if let Some(message) = &mut self.unanswered {
                    message.sent = true;
                }
                self.hearing.done();
                self.delivered(utterances, true, false).await;
            }
            Heard::Kept(utterances, id) => {
                if let Some(message) = &mut self.unanswered {
                    (message.sent, message.handed, message.kept) = (true, true, Some(id));
                }
                self.hearing.done();
                self.kept.push(id);
                self.delivered(utterances, true, true).await;
                if let Some(at) = self.early.iter().position(|(known, _)| *known == id) {
                    let (id, session) = self.early.remove(at);
                    self.arrived(id, session).await;
                }
            }
            Heard::Handed(utterances) => {
                if let Some(message) = &mut self.unanswered {
                    (message.sent, message.handed) = (true, true);
                }
                self.hearing.done();
                self.delivered(utterances, true, false).await;
                if !std::mem::replace(&mut self.starting, true) {
                    let focus = self.focus.clone();
                    self.say("A new session takes over. One moment.", focus.as_deref()).await;
                }
            }
            Heard::Done(utterances) => {
                self.hearing.done();
                self.delivered(utterances, true, true).await;
            }
            Heard::Idle(utterances) => {
                self.hearing.done();
                self.delivered(utterances, false, false).await;
            }
            Heard::Held => self.hearing.done(),
            Heard::Partial => {}
            Heard::Warm => self.warming = false,
            Heard::Failed(utterances) => {
                self.unanswered = None;
                self.hearing.done();
                self.turns.unsent();
                self.turn_active = false;
                if let Some(utterances) = utterances {
                    self.delivered(utterances, false, true).await;
                }
            }
        }
        self.emit_state().await;
    }

    /// `quiet` when there is no message to report on, or not yet.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn delivered(&mut self, utterances: u32, sent: bool, quiet: bool) {
        self.dealt = self.dealt.max(utterances);
        self.send(VoiceServerMsg::Delivered { utterances, sent, quiet }).await;
    }

    /// The daemon of `session` has message `id`.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn arrived(&mut self, id: Uuid, session: String) {
        let (session_id, turn_id) = (session.clone(), id.to_string());
        self.send(VoiceServerMsg::Received { session_id, turn_id }).await;
        let Some(at) = self.kept.iter().position(|known| *known == id) else {
            self.early.push((id, session));
            let over = self.early.len().saturating_sub(EARLY_FATES);
            self.early.drain(..over);
            return;
        };
        self.kept.remove(at);
        if let Some(message) = self.unanswered.as_mut().filter(|u| u.kept == Some(id)) {
            // Its session may still be archived before it answers.
            (message.handed, message.kept) = (session != message.to, None);
        }
        self.delivered(self.dealt, true, false).await;
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn settled(&mut self, id: Uuid, session: String, fate: VoiceFate) {
        match fate {
            VoiceFate::Arrived => self.arrived(id, session).await,
            VoiceFate::Waiting => {
                let name = self.name_of(&session);
                let line = format!("{name} can't be reached. I send your message once it is back.");
                self.say(&line, None).await;
            }
            VoiceFate::Lost { text } => {
                self.kept.retain(|known| *known != id);
                if self.unanswered.take_if(|u| u.kept == Some(id)).is_some() {
                    self.turns.unsent();
                    self.turn_active = false;
                }
                let turn_id = Some(id.to_string());
                let lost = VoiceServerMsg::Undelivered { session_id: session, text, turn_id };
                self.send(lost).await;
                self.say(NOT_DELIVERED, None).await;
                self.emit_state().await;
            }
        }
    }

    fn name_of(&self, session: &str) -> String {
        let name = self.desk.as_ref().and_then(|desk| at_desk(desk, |d| d.called(session)));
        let name = name.filter(|name| !name.trim().is_empty());
        name.map_or_else(|| "The session".to_owned(), |name| spoken_name(&name))
    }

    fn probe(&self) -> std::sync::MutexGuard<'_, Option<Probe>> {
        self.probe.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn reset_stream(&mut self) {
        self.sentences.clear();
        self.streamed.clear();
        self.ended.clear();
        self.ahead.clear();
        self.delta_item = None;
        self.pause_at = None;
    }

    fn mark_text(&self, source: &'static str) {
        let mut probe = self.probe();
        if let Some(p) = probe.as_mut() {
            p.first_text.get_or_insert_with(|| (Instant::now(), source));
        }
    }

    fn mark_sentence(&self) {
        let mut probe = self.probe();
        if let Some(p) = probe.as_mut() {
            p.first_sentence.get_or_insert_with(Instant::now);
        }
    }

    fn silence(&mut self) {
        self.generation += 1;
        let mouth = Mouth {
            backend: self.backend.clone(),
            prefs: self.prefs.clone(),
            probe: self.probe.clone(),
            out: self.out.clone(),
            hushed: self.hushed.subscribe(),
        };
        self.synth = spawn_synth(mouth, self.notice_tx.clone(), self.generation);
        self.queued = 0;
        self.done = 0;
        self.lines.clear();
        self.answered_before = 0;
        self.asked = self.asked.map(|(_, asking)| (0, asking));
        self.reset_stream();
        self.speaking = false;
    }

    async fn barge_in(&mut self) {
        self.silence();
        *self.probe() = None;
        let running = self.turn_active || self.under_way;
        if running {
            self.turns.cut();
        }
        let cut = self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).barge_in;
        if running
            && cut
            && let Err(message) = self.backend.interrupt(self.focus.clone()).await
        {
            self.send(VoiceServerMsg::Error { message }).await;
        }
        self.emit_state().await;
    }

    /// Learns whether the session read from now on is in the middle of a turn.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn look_up_turn(&mut self) {
        let Some(focus) = self.focus.clone() else { return };
        self.under_way = self.backend.in_turn(&focus).await;
        if self.under_way {
            let _ = self.turns.text();
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn skip(&mut self) {
        self.silence();
        self.turns.cut_open();
        self.emit_state().await;
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn resume(&mut self, from: Resume) {
        let Resume { conversation, utterances, again, heard, ticket, device, silent, plays } = from;
        self.plays = plays;
        let conversation = conversation.as_str();
        self.heard = heard;
        self.conversation = Some(conversation.to_owned());
        self.mute = silent;
        let hand_off = if silent {
            false
        } else {
            let ticket = ticket.and_then(|t| t.parse().ok());
            self.floor = self.backend.speaks(conversation, ticket, device);
            let replaces = self.floor.as_ref().is_some_and(|floor| floor.replaces);
            replaces || again
        };
        let claim = self.backend.take_over(conversation, utterances, again).await;
        // Only now: a message on its way holds the other one up for longer than that.
        self.behind_until = hand_off.then(|| Instant::now() + HAND_OFF);
        self.look_up_turn().await;
        // Of a reply under way, this connection saw no beginning: its next whole
        // block says what is missing.
        self.behind = again && self.under_way;
        if !silent && let Some(desk) = self.desk.clone() {
            self.waiting_stale = again;
            // A page may resume twice over one connection: then this desk is its own.
            if let Some(older) = claim.desk(desk.clone()).filter(|d| !Arc::ptr_eq(d, &desk)) {
                self.inherit(&desk, &older).await;
            }
        }
        let rest = claim.rest();
        let utterances = claim.base();
        *self.claim.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(claim);
        let ticket = self.floor.as_ref().map(|floor| floor.ticket.to_string());
        if again {
            // First: a browser that has nothing left to say closes on `resumed`.
            for message in self.backend.on_their_way().await {
                self.send(message.into()).await;
            }
        }
        self.send(VoiceServerMsg::Resumed { utterances, ticket }).await;
        if let Some((session, lines)) = rest {
            self.handed_off(&session, String::new(), lines).await;
        }
    }

    /// What waited on the connection before waits on, for whoever goes on for its
    /// session by now.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn inherit(&self, desk: &SharedDesk, older: &SharedDesk) {
        for id in at_desk(older, |d| d.heard_from()) {
            if !at_desk(desk, |d| d.knows(&id))
                && let Some(heir) = self.backend.heir(&id).await
            {
                at_desk(older, |d| d.supersede(&id, &heir.to));
            }
        }
        let left = at_desk(older, Desk::leave);
        at_desk(desk, |d| d.inherit(left));
    }

    /// The connection is over and the call may not be: the next one reads the rest
    /// of the answer. `taken_over`: it is there already.
    fn hand_on(&mut self, taken_over: bool) {
        let rest: Vec<String> = self.lines.drain(..).skip(self.answered_before).flatten().collect();
        let Some(session) = self.focus.clone().filter(|_| !self.mute && !rest.is_empty()) else {
            return;
        };
        if taken_over {
            let lines = Parting::Lines { session, heard: String::new(), lines: rest };
            self.backend.publish(lines);
        } else {
            claim_of(&self.claim).leave(session, rest);
        }
    }

    /// The user ended the call: only what they said last is still delivered.
    fn end(&mut self) {
        self.cut_at = None;
        self.mute = true;
        self.silence();
        self.floor = None;
        if let Some(conversation) = self.conversation.take() {
            self.backend.ends(conversation);
        }
    }

    const fn caught_up(&mut self) {
        self.behind = false;
        self.behind_until = None;
    }

    fn is_behind(&self) -> bool {
        self.behind || self.behind_until.is_some_and(|until| Instant::now() < until)
    }

    /// Another device speaks: this one stops at once, and still delivers.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn give_way(&mut self, Place { device, ended }: Place) {
        self.floor = None;
        self.mute = true;
        let leaving = Leaving {
            generation: self.generation,
            lines: std::mem::take(&mut self.lines),
            done: usize::try_from(self.done).unwrap_or(usize::MAX),
            until: Instant::now() + PAGE_ANSWER,
        };
        self.silence();
        self.leaving = Some(leaving);
        self.cut_at = Some(Instant::now() + CUT);
        self.send(VoiceServerMsg::Moved { device, ended }).await;
        self.emit_state().await;
    }

    /// Leaves to the next device what was not heard here: all but the first
    /// `heard` lines. When the page does not say, those it got count as heard.
    fn leave(&mut self, heard: Option<usize>) {
        let Some(Leaving { lines, done, .. }) = self.leaving.take() else { return };
        let Some(session) = self.focus.clone() else { return };
        let heard = heard.unwrap_or(done);
        let (heard, rest) = lines.split_at(heard.min(lines.len()));
        let heard = &heard[heard.len().saturating_sub(HEARD_LINES)..];
        let heard: Vec<&str> = heard.iter().flatten().map(String::as_str).collect();
        let lines: Vec<String> = rest.iter().flatten().cloned().collect();
        if !heard.is_empty() || !lines.is_empty() {
            self.backend.publish(Parting::Lines { session, heard: heard.join("\n"), lines });
        }
    }

    async fn unheard(&mut self, last: Option<String>, queued: Vec<VoiceQueued>) {
        if !self.mute {
            return;
        }
        let generation = self.leaving.as_ref().map(|l| l.generation.to_string());
        let line = last.as_deref().and_then(|id| id.split_once('-'));
        let line = line.filter(|(of, _)| Some(*of) == generation.as_deref());
        self.leave(Some(line.and_then(|(_, n)| n.parse().ok()).unwrap_or(0)));
        for VoiceQueued { id, session_id, text, urgent } in queued.into_iter().take(MAX_HANDED) {
            if self.backend.permits(&session_id).await {
                let queued = Queued { id, session_id, text, urgent, replaces: false };
                self.backend.publish(Parting::Queued(queued));
            }
        }
    }

    /// Reads on where the device before has stopped.
    async fn handed_off(&mut self, session: &str, heard: String, mut lines: Vec<String>) {
        let expected = self.behind_until.take().is_some_and(|until| Instant::now() < until);
        if self.mute || !expected || self.focus.as_deref() != Some(session) {
            return;
        }
        // The page has those it had received to the end, and plays them.
        let has = |line: &String| {
            let mut theirs = self.heard.split('\n');
            theirs.any(|l| l == line) || (line.contains('\n') && self.heard.contains(line.as_str()))
        };
        let lines = lines.split_off(lines.iter().rposition(has).map_or(0, |at| at + 1));
        self.behind = true;
        let before = [std::mem::take(&mut self.heard), heard].join("\n");
        self.heard = joined_lines(before.trim().to_owned(), &lines);
        self.enqueue_as(lines, Some(session)).await;
    }

    async fn control(&mut self, msg: VoiceClientMsg) {
        match msg {
            VoiceClientMsg::Resume {
                conversation,
                utterances,
                again,
                heard,
                ticket,
                device,
                silent,
                plays,
            } => {
                self.resume(Resume {
                    conversation,
                    utterances,
                    again,
                    heard,
                    ticket,
                    device,
                    silent,
                    plays,
                })
                .await;
            }
            VoiceClientMsg::End {} => self.end(),
            VoiceClientMsg::Unheard { last, queued } => self.unheard(last, queued).await,
            VoiceClientMsg::Attach { id, session_id, files } => {
                self.attachments.stage(id, session_id, files);
            }
            VoiceClientMsg::Interrupt {} => self.barge_in().await,
            VoiceClientMsg::Played { line_id } => self.played(&line_id),
            VoiceClientMsg::Quiet { after } => drop(self.listener.tx.send(Job::Quiet(after))),
            VoiceClientMsg::SendNow {} => {
                let _ = self.listener.tx.send(Job::Flush);
            }
            VoiceClientMsg::SpeechStart { to } => {
                let _ = self.listener.tx.send(Job::Resumed(true, to));
            }
            VoiceClientMsg::SpeakUp { session_id, lines } => {
                self.speak_up(&session_id, lines).await;
            }
            VoiceClientMsg::Hush {} => {
                self.hushed.send_replace(self.ups);
            }
            VoiceClientMsg::SpeechDrop {} => {
                let _ = self.listener.tx.send(Job::Resumed(false, None));
            }
            VoiceClientMsg::Roster { sessions } => self.roster(sessions).await,
            VoiceClientMsg::Cancel {} => {
                let _ = self.listener.tx.send(Job::Cancel);
            }
            VoiceClientMsg::Answer { session_id } => {
                let _ = self.listener.tx.send(Job::Answer(session_id));
            }
            VoiceClientMsg::Focus { session_id } => {
                let _ = self.listener.tx.send(Job::Pick(session_id));
            }
            VoiceClientMsg::Skip {} => self.skip().await,
            msg @ VoiceClientMsg::TalkedOver { .. } => talked_over(&msg),
            VoiceClientMsg::Mode {
                barge_in,
                spoken_style,
                voice,
                language,
                commands,
                stop_words,
            } => {
                if commands == Some(true) {
                    self.send(VoiceServerMsg::Commands {}).await;
                }
                let stop_words = stop_words.map(|words| crate::command::stop_words(&words));
                if stop_words.as_ref().is_some_and(|words| !words.is_empty()) {
                    self.send(VoiceServerMsg::StopWords {}).await;
                }
                let rewarm = {
                    let mut p =
                        self.prefs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    apply_mode(
                        &mut p,
                        commands,
                        stop_words,
                        barge_in,
                        spoken_style,
                        voice,
                        language.as_deref(),
                    )
                };
                if rewarm && self.listener.tx.send(Job::Warm).is_ok() {
                    self.warming = true;
                    self.emit_state().await;
                }
            }
            VoiceClientMsg::Part {}
            | VoiceClientMsg::Peek {}
            | VoiceClientMsg::StopPeek {}
            | VoiceClientMsg::UtteranceEnd {}
            | VoiceClientMsg::Ping {} => {}
        }
    }

    /// Reads out `to` instead: its name and `note`, then the answer it kept
    /// waiting.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn move_to(&mut self, to: Named, note: Option<String>) {
        self.silence();
        *self.probe() = None;
        self.turns = Turns::default();
        self.main = MainThread::default();
        self.blocks.clear();
        self.turn_active = false;
        self.focus = Some(to.id.clone());
        self.look_up_turn().await;
        let waiting = self.desk.as_ref().and_then(|desk| at_desk(desk, |d| d.take(&to.id)));
        let hello = format!("{}.", spoken_name(&to.name));
        self.say(&hello, Some(&to.id)).await;
        if let Some(note) = note {
            self.say(&note, None).await;
        }
        if let Some(answer) = waiting {
            self.say(&answer, Some(&to.id)).await;
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn say(&mut self, text: &str, session: Option<&str>) {
        let mut sentences = SentenceBuffer::default();
        sentences.push(text);
        let mut ready = sentences.drain();
        ready.extend(sentences.flush());
        self.enqueue_as(ready, session).await;
    }

    fn answered(&mut self) {
        self.unanswered = None;
        self.starting = false;
    }

    fn quiet(&self) -> bool {
        !self.speaking
            && self.hearing.count == 0
            && self.pause_at.is_none()
            && self.streamed.trim().is_empty()
    }

    /// Some may have been followed up while nobody was connected.
    #[tracing::instrument(target = "otel", skip_all)]
    async fn roster(&mut self, sessions: Vec<VoiceSession>) {
        let Some(desk) = self.desk.clone() else { return };
        let permitted = futures_util::future::join_all(
            sessions.iter().map(|session| self.backend.permits(&session.id)),
        )
        .await;
        let sessions: Vec<VoiceSession> =
            sessions.into_iter().zip(permitted).filter_map(|(s, may)| may.then_some(s)).collect();
        let named = |s: VoiceSession| {
            let VoiceSession { id, name, voice } = s;
            (Named { id, name, helper: false }, voice)
        };
        let ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
        let open = self.backend.roster().await;
        at_desk(&desk, |d| {
            d.fix(sessions.into_iter().map(named).collect());
            d.set_open(open);
        });
        for from in ids {
            if let Some(heir) = self.backend.heir(&from).await {
                self.superseded(&from, heir).await;
            }
        }
        self.tell_waiting().await;
    }

    async fn tell_waiting(&mut self) {
        let Some(desk) = self.desk.as_ref().filter(|desk| at_desk(desk, |d| d.fixed())) else {
            return;
        };
        let sessions = at_desk(desk, |d| d.waiting());
        if std::mem::take(&mut self.waiting_stale) || sessions != self.waiting {
            self.waiting.clone_from(&sessions);
            self.send(VoiceServerMsg::Waiting { sessions }).await;
        }
    }

    async fn superseded(&mut self, from: &str, mut heir: Heir) {
        let Some(desk) = &self.desk else { return };
        let known = at_desk(desk, |d| d.knows(from) || d.focus().id == from);
        heir.to = at_desk(desk, |d| d.supersede(from, &heir.to));
        if known && at_desk(desk, |d| d.fixed()) {
            let (from, to) = (from.to_owned(), heir.to.id.clone());
            self.send(VoiceServerMsg::Superseded { from, to }).await;
        }
        if self.focus.as_deref() != Some(from) {
            return;
        }
        // At once: the browser lets go when the session it knows is archived.
        let Named { id: session_id, name, .. } = heir.to.clone();
        self.send(VoiceServerMsg::Session { session_id, name, follows: true }).await;
        if let Some(before) = self.heir.replace(heir)
            && let Some(last) = self.unanswered.as_mut().filter(|u| u.to == before.to.id)
        {
            from.clone_into(&mut last.to);
        }
    }

    /// Goes on with the session that continues this one, in a pause.
    async fn succeed(&mut self) {
        let sending = self.unanswered.as_ref().is_some_and(|u| !u.sent);
        let working = |heir: &Heir| {
            let old = self.unanswered.as_ref().is_none_or(|u| u.to != heir.to.id && !u.handed);
            !heir.archived && self.turn_active && old
        };
        if !self.quiet() || sending || self.heir.as_ref().is_none_or(working) {
            return;
        }
        let Some(Heir { to, archived }) = self.heir.take() else { return };
        self.backend.follow(to.id.clone()).await;
        self.reset_stream();
        self.under_way = false;
        self.turns = Turns::default();
        self.main = MainThread::default();
        self.blocks.clear();
        self.turn_active = false;
        let replaced = self.focus.replace(to.id.clone());
        let started = std::mem::take(&mut self.starting);
        let theirs = |u: &mut Unanswered| u.to == to.id || replaced.as_ref() == Some(&u.to);
        if let Some(Unanswered { to: got, message, own, handed, kept, .. }) =
            self.unanswered.take_if(theirs)
            && (archived || handed || got == to.id)
        {
            // An archived session never answers what it got last.
            let sent = if handed || got == to.id {
                Ok(Delivery::Sent)
            } else {
                self.backend.send_message(Some(to.id.clone()), message.clone(), own).await
            };
            match sent {
                Ok(_) => {
                    self.turns.sent();
                    self.turn_active = true;
                    let ready = self.main.prompt(&message);
                    self.play(ready).await;
                    self.unanswered = Some(Unanswered {
                        to: to.id.clone(),
                        message,
                        own,
                        sent: true,
                        handed: kept.is_some(),
                        kept,
                    });
                }
                Err(message) => {
                    self.send(VoiceServerMsg::Error { message }).await;
                }
            }
        }
        let several = self.desk.as_ref().is_some_and(|desk| at_desk(desk, |d| d.several()));
        let line = if several {
            format!("{} goes on in a new session.", spoken_name(&to.name))
        } else {
            "I go on in a new session.".to_owned()
        };
        if !started {
            self.say(&line, Some(&to.id)).await;
        }
        let said = self
            .desk
            .as_ref()
            .map(|desk| at_desk(desk, |d| (d.waiting().contains(&to.id), d.take(&to.id))));
        if let Some((over, Some(answer))) = said {
            // Words of a turn that goes on do not answer what was just sent.
            if over {
                self.unanswered = None;
                self.turn_active = false;
            }
            self.say(&answer, Some(&to.id)).await;
        }
        self.emit_state().await;
    }

    /// A session that answered while the user spoke with another says so,
    /// once nothing else is being said.
    async fn announce(&mut self) {
        let Some(desk) = &self.desk else { return };
        if !self.quiet() {
            return;
        }
        if let Some((from, line)) = at_desk(desk, Desk::announce) {
            self.say(&line, Some(&from.id)).await;
        }
    }

    /// A session out of focus: its last words wait until its turn is over.
    fn aside(&self, session: &str, signal: Signal) {
        let Some(desk) = &self.desk else { return };
        match signal {
            Signal::TurnStart(prompt) => at_desk(desk, |d| d.began(session, &prompt)),
            Signal::Text(block) => at_desk(desk, |d| d.said(session, &block.content)),
            Signal::TurnEnd => at_desk(desk, |d| d.done(session)),
            _ => {}
        }
    }

    async fn enqueue(&mut self, sentences: Vec<String>) {
        let focus = self.focus.clone();
        self.enqueue_as(sentences, focus.as_deref()).await;
    }

    /// `session` says it; `None` is cctui itself.
    async fn enqueue_as(&mut self, sentences: Vec<String>, session: Option<&str>) {
        for s in sentences {
            if s.trim().is_empty() {
                continue;
            }
            self.mark_sentence();
            let line = Line { text: s, session: session.map(str::to_owned), up: None };
            if !self.speak(line).await {
                break;
            }
        }
        self.emit_state().await;
    }

    async fn speak(&mut self, line: Line) -> bool {
        if self.mute {
            return false;
        }
        self.speaking = true;
        let own = line.up.is_none() && line.session.is_some() && line.session == self.focus;
        self.lines.push(own.then(|| line.text.clone()));
        {
            let mut aloud = self.aloud.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            aloud.push_back(line.text.clone());
            let over = aloud.len().saturating_sub(ALOUD_LINES);
            aloud.drain(..over);
        }
        let sent = self.synth.tx.send(line).await.is_ok();
        self.queued += u64::from(sent);
        sent
    }

    /// Reads out what a session of the call queued, after its name unless the
    /// user is with it already.
    async fn speak_up(&mut self, session: &str, lines: Vec<String>) {
        let Some(name) = self.desk.as_ref().and_then(|d| at_desk(d, |d| d.called(session))) else {
            return;
        };
        self.ups += 1;
        let run = self.ups;
        let hello = (self.focus.as_deref() != Some(session))
            .then(|| (0, format!("{} here.", spoken_name(&name))));
        for (said, text) in hello.into_iter().chain((1..).zip(lines)) {
            let up = Some(Up { run, said });
            if !self.speak(Line { text, session: Some(session.to_owned()), up }).await {
                break;
            }
        }
        self.emit_state().await;
    }

    /// The desk keeps what the running turn of the session in focus is about,
    /// for when the user has left it.
    fn in_focus(&self, signal: &Signal) {
        let (Some(desk), Some(focus)) = (&self.desk, &self.focus) else { return };
        match signal {
            Signal::TurnStart(prompt) => at_desk(desk, |d| d.began(focus, prompt)),
            Signal::Text(_) => at_desk(desk, |d| d.began(focus, "")),
            Signal::TurnEnd => at_desk(desk, |d| d.ended(focus)),
            _ => {}
        }
    }

    async fn signal(&mut self, sig: Signal) {
        let sig = match sig {
            Signal::Superseded { from, heir } => return self.superseded(&from, heir).await,
            Signal::Of { session, signal } if self.focus.as_ref() == Some(&session) => *signal,
            Signal::Of { session, signal } => return self.aside(&session, *signal),
            Signal::Queued(Queued { id, session_id, text, urgent, replaces }) => {
                let msg = VoiceServerMsg::Queued { id, session_id, text, urgent, replaces };
                self.send(msg).await;
                return;
            }
            Signal::HandedOff { session, heard, lines } => {
                return self.handed_off(&session, heard, lines).await;
            }
            Signal::Settled { id, session, fate } => return self.settled(id, session, fate).await,
            sig => sig,
        };
        self.in_focus(&sig);
        match sig {
            Signal::Of { .. }
            | Signal::Superseded { .. }
            | Signal::Queued(_)
            | Signal::HandedOff { .. }
            | Signal::Settled { .. } => {}
            Signal::TurnStart(prompt) => {
                // Now it is in the history the follow-up is told of.
                self.caught_up();
                let echo = squash(&prompt);
                self.unanswered.take_if(|u| echo.contains(&squash(&u.message)));
                self.ended.clear();
                self.ahead.clear();
                self.blocks.clear();
                let id = self.turns.start();
                if !self.turns.is_cut(id) {
                    self.turn_active = true;
                    self.emit_state().await;
                }
                let ready = self.main.prompt(&prompt);
                self.play(ready).await;
            }
            Signal::Request { id, user_text } => self.main.request(id, &user_text),
            Signal::Delta { item, text } => {
                let ready = self.main.delta(item, text);
                if !ready.is_empty() {
                    self.answered();
                }
                self.play(ready).await;
            }
            Signal::Text(block) => {
                self.answered();
                let id = self.turns.text();
                if !self.turns.is_cut(id) {
                    self.block(&block).await;
                }
            }
            Signal::TurnEnd => self.turn_end().await,
        }
    }

    async fn play(&mut self, ready: Vec<Delta>) {
        if ready.is_empty() {
            return;
        }
        let id = self.turns.text();
        if self.turns.is_cut(id) || self.is_behind() {
            return;
        }
        for (item, text) in ready {
            self.delta(item, &text).await;
        }
    }

    async fn delta(&mut self, item: String, text: &str) {
        self.mark_text("delta");
        if self.delta_item.is_none() {
            self.ended.clear();
        } else if self.delta_item.as_ref().is_some_and(|last| *last != item) {
            self.sentences.push("\n\n");
            self.streamed.push('\n');
            let ready = self.sentences.pause();
            self.enqueue(ready).await;
        }
        self.delta_item = Some(item);
        let text = &text[spoken_ahead(&mut self.ahead, text)..];
        if text.is_empty() {
            return;
        }
        self.streamed.push_str(text);
        self.sentences.push(text);
        let ready = self.sentences.drain();
        self.enqueue(ready).await;
        self.pause_at = self.sentences.has_pending().then(|| Instant::now() + PAUSE_FLUSH);
    }

    /// A final block: spoken whole when nothing streamed, otherwise only
    /// what its deltas missed.
    async fn block(&mut self, block: &Block) {
        let key = BlockKey::of(block);
        if self.blocks.contains(&key) {
            return;
        }
        self.blocks.push(key);
        self.caught_up();
        let content = block.content.as_str();
        self.mark_text("block");
        if !self.streamed.trim().is_empty() {
            let (later, missed) = reconcile(&self.streamed, content);
            self.streamed = later;
            self.sentences.push(&missed);
            self.ahead = missed;
            if !self.streamed.is_empty() {
                let ready = self.sentences.drain();
                self.enqueue(ready).await;
                return;
            }
        } else if self.ended.trim().is_empty() {
            self.sentences.push(&unsaid_of(&self.heard, content));
            self.ahead = squash(content);
        } else {
            let (later, missed) = reconcile(&self.ended, content);
            self.ended = later;
            self.sentences.push(&missed);
        }
        self.pause_at = None;
        let ready = self.sentences.flush();
        self.enqueue(ready).await;
    }

    async fn pause(&mut self) {
        self.pause_at = None;
        let ready = self.sentences.pause();
        self.enqueue(ready).await;
    }

    async fn turn_end(&mut self) {
        self.main.new_turn();
        self.under_way = false;
        if !self.blocks.is_empty() {
            self.heard.clear();
        }
        let id = self.turns.end();
        if !self.streamed.trim().is_empty() {
            self.ended = std::mem::take(&mut self.streamed);
        }
        self.ahead.clear();
        self.delta_item = None;
        self.pause_at = None;
        if self.turns.is_cut(id) {
            self.turn_active = self.turns.pending > 0;
        } else {
            let ready = self.sentences.flush();
            self.enqueue(ready).await;
            self.turns.pending = 0;
            self.turn_active = false;
        }
        {
            let mut probe = self.probe();
            if probe.is_some_and(|p| p.first_sentence.is_none()) {
                *probe = None;
            }
        }
        self.emit_state().await;
    }

    /// The user has heard the lines from `from` up to `to`: a question among
    /// them, by the session in focus, comes after the desk's own.
    fn read_out(&self, from: u64, to: u64) {
        let (Some((asked, asking)), Some(focus)) = (self.asked, &self.focus) else { return };
        let at = |n: u64| usize::try_from(n).unwrap_or(usize::MAX).min(self.lines.len());
        let from = at(asked.max(from));
        if self.lines[from..at(to).max(from)].iter().flatten().any(|line| asks(line)) {
            let _ = self.listener.tx.send(Job::Overtaken(focus.clone(), asking));
        }
    }

    fn played(&self, line_id: &str) {
        let line = line_id.split_once('-').filter(|(of, _)| *of == self.generation.to_string());
        if let Some(n) = line.and_then(|(_, n)| n.parse::<u64>().ok()) {
            self.read_out(n.saturating_sub(1), n);
        }
    }

    #[tracing::instrument(target = "otel", skip_all)]
    async fn notice(&mut self, n: Notice) {
        if n.generation == self.generation {
            self.speaking = n.busy || n.done < self.queued;
            // Another page says nothing of what was heard: made is as good as.
            if !self.plays {
                self.read_out(self.done, n.done);
            }
            self.done = n.done;
            self.emit_state().await;
        }
    }
}

/// What a connection starts from.
struct Resume {
    conversation: String,
    utterances: u32,
    again: bool,
    heard: String,
    ticket: Option<String>,
    device: Option<String>,
    silent: bool,
    plays: bool,
}

/// Whether a sentence of `line` is a question; a "?" inside a link is none.
fn asks(line: &str) -> bool {
    let end = |w: &str| w.trim_end_matches(['"', '\'', '”', '»', ')', '*']).ends_with('?');
    line.split_whitespace().any(end)
}

fn joined_lines(heard: String, lines: &[String]) -> String {
    std::iter::once(heard).chain(lines.iter().cloned()).collect::<Vec<_>>().join("\n")
}

async fn moved(floor: &mut Option<Floor>) -> Place {
    match floor {
        Some(floor) => floor.moved().await,
        None => std::future::pending().await,
    }
}

/// Splits a final block against the text streamed ahead of it: the streamed
/// text later blocks still account for, and the part of the block its
/// deltas never carried.
fn reconcile(streamed: &str, block: &str) -> (String, String) {
    let raw = (streamed, block);
    let (streamed, block) = (squash(streamed), squash(block));
    if let Some(later) = streamed.strip_prefix(block.as_str()) {
        return (later.trim_start().to_owned(), String::new());
    }
    if let Some(missed) = block.strip_prefix(streamed.as_str()) {
        return (String::new(), as_written(raw.1, missed).to_owned());
    }
    if block.ends_with(streamed.as_str()) {
        return (String::new(), String::new());
    }
    if let Some(split) = near_split(&streamed, &block) {
        return split;
    }
    let missed = unsaid(raw.0, raw.1);
    tracing::info!(
        streamed = streamed.len(),
        block = block.len(),
        missed = missed.len(),
        "voice: a block differs from its stream"
    );
    // On a line of its own: what is still buffered may end inside a word.
    let missed = if missed.is_empty() { missed } else { format!("\n{missed}") };
    (streamed, missed)
}

/// The end of `block` that reads as `missed`, in its own lines: a table and
/// code are known by them.
fn as_written<'a>(block: &'a str, missed: &str) -> &'a str {
    let letters = missed.chars().filter(|c| !c.is_whitespace()).count();
    let Some(before) = letters.checked_sub(1) else { return "" };
    let mut from_end = block.char_indices().rev().filter(|(_, c)| !c.is_whitespace());
    let start = from_end.nth(before).map_or(0, |(i, _)| i);
    &block[block[..start].trim_end().len()..]
}

/// `content` without what `heard` already holds; all of it when nothing was heard.
fn unsaid_of(heard: &str, content: &str) -> String {
    if heard.trim().is_empty() { content.to_owned() } else { unsaid(heard, content) }
}

/// How many bytes of `text` repeat `ahead`, whitespace aside, consuming them
/// from it; a delta that departs from `ahead` empties it.
fn spoken_ahead(ahead: &mut String, text: &str) -> usize {
    if ahead.is_empty() {
        return 0;
    }
    let mut said = ahead.as_str();
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        let Some(rest) = said.trim_start().strip_prefix(c) else {
            ahead.clear();
            return i;
        };
        said = rest;
    }
    *ahead = said.to_owned();
    text.len()
}

/// [`reconcile`] for a block that differs from its streamed text by a few
/// characters, which must not be read out twice.
fn near_split(streamed: &str, block: &str) -> Option<(String, String)> {
    let streamed: Vec<char> = streamed.chars().collect();
    let block: Vec<char> = block.chars().collect();
    let len = streamed.len().min(block.len());
    if len < 20 {
        return None;
    }
    let (ours, theirs) = (&streamed[..len], &block[..len]);
    let same = |(a, b): &(&char, &char)| a == b;
    let prefix = ours.iter().zip(theirs).take_while(same).count();
    let suffix = ours.iter().rev().zip(theirs.iter().rev()).take_while(same).count();
    if (prefix + suffix) * 10 < len * 9 {
        return None;
    }
    let rest = |chars: &[char]| chars[len..].iter().collect::<String>().trim_start().to_owned();
    Some((rest(&streamed), rest(&block)))
}

/// A line in the log for somebody who talked over a reply in vain: numbers only.
fn talked_over(told: &VoiceClientMsg) {
    let VoiceClientMsg::TalkedOver { reason, talked_ms, counted_ms, needed_ms, heard, reply, echo } =
        told
    else {
        return;
    };
    tracing::info!(
        ?reason,
        talked_ms,
        counted_ms,
        needed_ms,
        heard,
        reply,
        echo,
        "voice: a reply was talked over and went on"
    );
}

/// Applies a `mode` frame; true when the spoken language changed.
fn apply_mode(
    p: &mut Prefs,
    commands: Option<bool>,
    stop_words: Option<Vec<StopWord>>,
    barge_in: Option<bool>,
    spoken_style: Option<SpokenStyle>,
    voice: Option<String>,
    language: Option<&str>,
) -> bool {
    p.commands = commands.unwrap_or(p.commands);
    if let Some(words) = stop_words {
        p.stop_words = words;
    }
    if let Some(b) = barge_in {
        p.barge_in = b;
    }
    if let Some(s) = spoken_style {
        p.spoken_style = Some(s);
    }
    if let Some(v) = voice {
        p.voice = Some(v).filter(|v| !v.trim().is_empty());
    }
    let Some(lang) = language else { return false };
    let lang = picked_language(lang);
    let changed = p.language != lang;
    p.language = lang;
    changed
}

/// A language pick as the speech service takes it; `None` for auto.
#[must_use]
pub fn picked_language(raw: &str) -> Option<String> {
    Some(raw.trim().to_ascii_lowercase()).filter(|l| !l.is_empty() && l != "auto")
}

/// Runs until the browser side closes, or connects again. `signals` is the session's bus as
/// the glue reads it; `out` carries control frames and audio back.
pub async fn run_voice_loop<B: VoiceBackend>(
    backend: Arc<B>,
    prefs: Prefs,
    mut inbound: mpsc::Receiver<Inbound>,
    mut signals: mpsc::Receiver<Signal>,
    out: mpsc::Sender<Outbound>,
) {
    let (notice_tx, mut notices) = mpsc::unbounded_channel();
    let (heard_tx, mut heard) = mpsc::channel(UTTERANCE_QUEUE);
    let mut engine = Engine::new(backend, prefs, out, notice_tx, heard_tx);
    engine.emit_state().await;
    loop {
        let pause = engine.pause_at;
        let leaves = engine.leaving.as_ref().map(|l| l.until);
        let cut = engine.cut_at;
        let taken_over = claim_of(&engine.claim).taken_over();
        tokio::select! {
            () = taken_over.cancelled() => break,
            device = moved(&mut engine.floor) => engine.give_way(device).await,
            () = sleep_until(leaves.unwrap_or_else(Instant::now)), if leaves.is_some() => {
                engine.leave(None);
            }
            () = sleep_until(cut.unwrap_or_else(Instant::now)), if cut.is_some() => {
                tracing::warn!("voice call: the page did not let go, its connection is cut");
                break;
            }
            msg = inbound.recv() => match msg {
                Some(Inbound::Audio(audio)) => engine.utterance(audio, true).await,
                Some(Inbound::Part(audio)) => engine.utterance(audio, false).await,
                Some(Inbound::Peek(audio)) => {
                    let _ = engine.listener.tx.send(Job::Peek(audio));
                }
                Some(Inbound::StopPeek(audio)) => {
                    let _ = engine.listener.tx.send(Job::StopPeek(audio));
                }
                Some(Inbound::UtteranceEnd) => engine.utterance_end().await,
                Some(Inbound::Control(c)) => engine.control(c).await,
                None => break,
            },
            sig = signals.recv() => match sig {
                Some(sig) => engine.signal(sig).await,
                None => break,
            },
            Some(n) = notices.recv() => engine.notice(n).await,
            Some(h) = heard.recv() => engine.heard(h).await,
            () = sleep_until(pause.unwrap_or_else(Instant::now)), if pause.is_some() => {
                engine.pause().await;
            }
        }
        engine.succeed().await;
        engine.announce().await;
        engine.tell_waiting().await;
    }
    let taken_over = claim_of(&engine.claim).taken_over().is_cancelled();
    engine.hand_on(taken_over);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resume::Conversations;
    use crate::speech::SttInput;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Semaphore;

    const STT_KEEPALIVE: Duration = Duration::from_mins(30);

    #[derive(Default)]
    #[allow(clippy::struct_excessive_bools)]
    struct Mock {
        transcript: Mutex<String>,
        sent: Mutex<Vec<String>>,
        sent_to: Mutex<Vec<Option<String>>>,
        /// The voice of each synthesis.
        voices: Mutex<Vec<Option<String>>>,
        desk: Option<SharedDesk>,
        heirs: Mutex<Vec<(String, Heir)>>,
        /// Messages start a follow-up.
        hands_over: AtomicBool,
        /// Messages are kept, under this id, until somebody confirms them.
        keeps: Option<Uuid>,
        on_their_way: Vec<OnItsWay>,
        refuses: bool,
        /// A plan (`true`) or question open in every session.
        open: Mutex<Option<bool>>,
        synthesized: Mutex<Vec<String>>,
        interrupts: Mutex<u32>,
        /// Stop words told to what is lent.
        stops: Mutex<Vec<String>>,
        /// An app is lent to every session.
        lent: bool,
        /// What was said over a reply and is no stop word.
        over: Mutex<Vec<String>>,
        /// Whether each message was surely the user's.
        own: Mutex<Vec<bool>>,
        /// Sessions at work.
        at_work: Mutex<Vec<String>>,
        /// Each synthesis streams forever, so a cancel is observable.
        stall: bool,
        /// Each transcription waits for a permit.
        stt_gate: Option<Arc<Semaphore>>,
        send_gate: Option<Arc<Semaphore>>,
        /// The transcript is the utterance's bytes.
        echo: bool,
        stt_dropped: Arc<AtomicBool>,
        /// Each warm-up waits for a permit.
        warm_gate: Option<Arc<Semaphore>>,
        /// `warm <lang>` and `hear <lang>` in call order.
        stt_calls: Mutex<Vec<String>>,
        /// Syntheses left to fail.
        synth_failures: Mutex<u32>,
        /// Transcriptions left to fail.
        stt_failures: Mutex<u32>,
        /// Each transcript is `p<n>`, numbered in call order.
        numbered: bool,
        heard_n: AtomicUsize,
        /// Utterances are heard live: each partial is the parts so far, as
        /// text, joined by spaces.
        streaming: bool,
        min_part_ms: Option<u32>,
        /// Streams left to fail to open.
        stream_open_failures: Mutex<u32>,
        /// Close codes the next streams fail with at their first audio.
        stream_closes: Mutex<Vec<u16>>,
        /// Streams their engine closed.
        streams_closed: Arc<AtomicUsize>,
        /// Streams end each utterance with an empty final.
        empty_finals: bool,
        /// Streams send a final after each part, as a service that detects
        /// the end of speech itself.
        final_each_part: bool,
        warm_fails: bool,
        parted: Mutex<Vec<Parting>>,
        /// Sessions of somebody else.
        barred: Vec<String>,
        conversations: Arc<Conversations>,
    }

    /// Flags a transcription dropped before it finished.
    struct Unfinished(Option<Arc<AtomicBool>>);

    impl Drop for Unfinished {
        fn drop(&mut self) {
            if let Some(flag) = self.0.take() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    impl Mock {
        fn log<T: Clone>(m: &Mutex<T>) -> T {
            m.lock().unwrap().clone()
        }

        fn stt(&self, what: &str, language: Option<&str>) {
            self.stt_calls.lock().unwrap().push(format!("{what} {}", language.unwrap_or("-")));
        }

        fn warms(&self) -> usize {
            Self::log(&self.stt_calls).iter().filter(|c| c.starts_with("warm")).count()
        }

        fn calls(&self, what: &str) -> usize {
            Self::log(&self.stt_calls).iter().filter(|c| c.starts_with(what)).count()
        }

        fn live() -> Self {
            Self { streaming: true, echo: true, ..Self::default() }
        }
    }

    impl VoiceBackend for Mock {
        async fn transcribe(&self, audio: Bytes, language: Option<&str>) -> Result<String, String> {
            tracing::info_span!("transcribe", bytes = audio.len())
                .in_scope(|| tracing::warn!("transcribing"));
            self.peek(audio, language).await
        }
        async fn peek(&self, audio: Bytes, language: Option<&str>) -> Result<String, String> {
            self.stt("hear", language);
            let mut unfinished = Unfinished(Some(self.stt_dropped.clone()));
            if let Some(gate) = &self.stt_gate {
                gate.acquire().await.unwrap().forget();
            }
            unfinished.0 = None;
            let failed = {
                let mut failures = self.stt_failures.lock().unwrap();
                let failed = *failures > 0;
                if failed {
                    *failures -= 1;
                }
                failed
            };
            if failed {
                return Err("speech service unreachable".into());
            }
            if self.numbered {
                return Ok(format!("p{}", self.heard_n.fetch_add(1, Ordering::SeqCst) + 1));
            }
            if self.echo {
                return Ok(String::from_utf8_lossy(&audio).into_owned());
            }
            Ok(Self::log(&self.transcript))
        }
        async fn warm_up(&self, language: Option<&str>) -> Result<(), String> {
            self.stt("warm", language);
            if let Some(gate) = &self.warm_gate {
                gate.acquire().await.unwrap().forget();
            }
            if self.warm_fails {
                return Err("transcription failed: 500".into());
            }
            Ok(())
        }
        fn keepalive(&self, _language: Option<&str>) -> Duration {
            STT_KEEPALIVE
        }
        fn streams(&self, _language: Option<&str>) -> bool {
            self.streaming
        }
        fn min_part_ms(&self) -> Option<u32> {
            self.min_part_ms
        }
        async fn stream(&self, language: Option<&str>) -> Result<SttStream, SpeechError> {
            self.stt("stream", language);
            let failed = {
                let mut failures = self.stream_open_failures.lock().unwrap();
                let failed = *failures > 0;
                if failed {
                    *failures -= 1;
                }
                failed
            };
            if failed {
                return Err(SpeechError::Transport("connection refused".into()));
            }
            let close = {
                let mut closes = self.stream_closes.lock().unwrap();
                (!closes.is_empty()).then(|| closes.remove(0))
            };
            let (stream, mut input, events) = SttStream::channel();
            let closed = self.streams_closed.clone();
            let (empty_finals, final_each_part) = (self.empty_finals, self.final_each_part);
            tokio::spawn(async move {
                let mut parts: Vec<String> = Vec::new();
                while let Some(cmd) = input.recv().await {
                    let event = match cmd {
                        SttInput::Audio(_) if let Some(code) = close => {
                            let detail = "nope".to_owned();
                            let _ = events.send(Err(SpeechError::StreamClosed { code, detail }));
                            return;
                        }
                        SttInput::Audio(pcm) => {
                            parts.push(String::from_utf8_lossy(&pcm).into_owned());
                            let partial = SttEvent::Partial(parts.join(" "));
                            if final_each_part {
                                let _ = events.send(Ok(partial));
                                SttEvent::Final(std::mem::take(&mut parts).join(" "))
                            } else {
                                partial
                            }
                        }
                        SttInput::End => {
                            let text = std::mem::take(&mut parts).join(" ");
                            SttEvent::Final(if empty_finals { String::new() } else { text })
                        }
                    };
                    let _ = events.send(Ok(event));
                }
                closed.fetch_add(1, Ordering::SeqCst);
            });
            Ok(stream)
        }
        async fn synthesize(&self, text: &str, voice: Option<&str>) -> Result<AudioStream, String> {
            let mut failures = self.synth_failures.lock().unwrap();
            let failed = *failures > 0;
            if failed {
                *failures -= 1;
            }
            drop(failures);
            if failed {
                return Err("speech service unreachable".into());
            }
            self.synthesized.lock().unwrap().push(text.to_owned());
            self.voices.lock().unwrap().push(voice.map(str::to_owned));
            let bytes = Bytes::from(text.to_owned());
            if self.stall {
                let s = futures_util::stream::once(async move { Ok(bytes) })
                    .chain(futures_util::stream::pending());
                return Ok(s.boxed());
            }
            Ok(futures_util::stream::iter(vec![Ok(bytes)]).boxed())
        }
        async fn send_message(
            &self,
            to: Option<String>,
            text: String,
            own: bool,
        ) -> Result<Delivery, String> {
            self.own.lock().unwrap().push(own);
            self.sent_to.lock().unwrap().push(to);
            self.sent.lock().unwrap().push(text);
            if let Some(gate) = &self.send_gate {
                gate.acquire().await.unwrap().forget();
            }
            if self.refuses {
                return Err("db error".into());
            }
            Ok(if self.hands_over.load(Ordering::SeqCst) {
                Delivery::Handed { id: Uuid::nil(), instruction: true }
            } else {
                self.keeps.map_or(Delivery::Sent, Delivery::Kept)
            })
        }
        async fn on_their_way(&self) -> Vec<OnItsWay> {
            self.on_their_way.clone()
        }
        fn desk(&self) -> Option<SharedDesk> {
            self.desk.clone()
        }
        async fn heir(&self, session: &str) -> Option<Heir> {
            self.heirs.lock().unwrap().iter().find(|(from, _)| from == session).map(|h| h.1.clone())
        }
        async fn permits(&self, session: &str) -> bool {
            !self.barred.iter().any(|id| id == session)
        }
        async fn open_prompt(&self, _session: &str) -> Option<bool> {
            *self.open.lock().unwrap()
        }
        async fn in_turn(&self, session: &str) -> bool {
            self.at_work.lock().unwrap().iter().any(|id| id == session)
        }
        async fn said_stop(&self, word: &str) {
            self.stops.lock().unwrap().push(word.to_owned());
        }
        async fn lost_on(&self, _to: Option<&str>, _text: &str) -> Option<String> {
            self.lent.then(|| "Osprey".to_owned())
        }
        async fn said_over(&self, text: &str) -> Option<String> {
            self.over.lock().unwrap().push(text.to_owned());
            self.lent.then(|| "Osprey".to_owned())
        }
        async fn interrupt(&self, _to: Option<String>) -> Result<(), String> {
            *self.interrupts.lock().unwrap() += 1;
            Ok(())
        }
        fn speaks(
            &self,
            conversation: &str,
            ticket: Option<i64>,
            device: Option<String>,
        ) -> Option<Floor> {
            Some(self.conversations.speak("me", conversation, ticket, device, "w"))
        }
        fn ends(&self, conversation: String) {
            self.conversations.end("me", &conversation);
        }
        fn publish(&self, event: Parting) {
            self.parted.lock().unwrap().push(event);
        }
        async fn take_over(&self, conversation: &str, utterances: u32, again: bool) -> Claim {
            self.conversations.take_over("me", conversation, utterances, again).await
        }
    }

    struct Harness {
        mock: Arc<Mock>,
        inbound: mpsc::Sender<Inbound>,
        signals: mpsc::Sender<Signal>,
        out: mpsc::Receiver<Outbound>,
        _task: tokio::task::JoinHandle<()>,
    }

    fn start_cold(mock: Mock, prefs: Prefs) -> Harness {
        connect(Arc::new(mock), prefs)
    }

    fn connect(mock: Arc<Mock>, prefs: Prefs) -> Harness {
        let (inbound, in_rx) = mpsc::channel(8);
        let (signals, sig_rx) = mpsc::channel(8);
        let (out_tx, out) = mpsc::channel(64);
        let task = tokio::spawn(run_voice_loop(mock.clone(), prefs, in_rx, sig_rx, out_tx));
        Harness { mock, inbound, signals, out, _task: task }
    }

    /// A loop past its opening warm-up.
    async fn start(mock: Mock, prefs: Prefs) -> Harness {
        let mut h = start_cold(mock, prefs);
        let frames = h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(frames, vec![state(VoiceState::Warming), state(VoiceState::Listening)]);
        h
    }

    impl Harness {
        /// Frames until `pred` matches one (included), or a timeout.
        async fn collect_until(&mut self, pred: impl Fn(&Outbound) -> bool) -> Vec<Outbound> {
            let mut got = Vec::new();
            let deadline = tokio::time::sleep(Duration::from_secs(2));
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    Some(f) = self.out.recv() => {
                        let done = pred(&f);
                        got.push(f);
                        if done { return got; }
                    }
                    () = &mut deadline => panic!("timed out; frames so far: {got:?}"),
                }
            }
        }

        async fn quiet(&mut self) -> Vec<Outbound> {
            let mut got = Vec::new();
            while let Ok(Some(f)) =
                tokio::time::timeout(Duration::from_millis(100), self.out.recv()).await
            {
                got.push(f);
            }
            got
        }
    }

    fn state(s: VoiceState) -> Outbound {
        Outbound::Control(VoiceServerMsg::State { state: s })
    }

    fn delta(item: &str, text: &str) -> Signal {
        Signal::Delta { item: item.into(), text: text.into() }
    }

    fn turn_start() -> Signal {
        Signal::TurnStart(String::new())
    }

    fn request(id: &str, user_text: &str) -> Signal {
        Signal::Request { id: id.into(), user_text: user_text.into() }
    }

    /// A loop that sent one spoken prompt, and that prompt as it left.
    async fn sent_a_prompt() -> (Harness, String) {
        let mock = Mock { transcript: Mutex::new("what time is it".into()), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let sent = Mock::log(&h.mock.sent).remove(0);
        (h, sent)
    }

    fn is_speak_start(f: &Outbound) -> bool {
        matches!(f, Outbound::Control(VoiceServerMsg::SpeakStart { .. }))
    }

    fn is_transcript(f: &Outbound) -> bool {
        matches!(f, Outbound::Control(VoiceServerMsg::Transcript { .. }))
    }

    /// A reply being spoken, then a new utterance barging in on it, as the
    /// browser does it: an `interrupt` at speech start, the audio after.
    async fn cut_a_turn_with_a_new_utterance() -> Harness {
        let mock = Mock { transcript: Mutex::new("go".into()), stall: true, ..Mock::default() };
        let mut h = start(mock, Prefs { barge_in: true, ..Prefs::default() }).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Alpha.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Alpha."))).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(Mock::log(&h.mock.interrupts), 1);
        assert_eq!(Mock::log(&h.mock.sent).len(), 2);
        h
    }

    #[tokio::test(start_paused = true)]
    async fn a_cut_turns_leftovers_never_play_in_the_next_turn() {
        let mut h = cut_a_turn_with_a_new_utterance().await;
        h.signals.send(delta("m:0", "Late del")).await.unwrap();
        h.signals.send(Signal::Text("Late delta. Leftover.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        let frames = h.quiet().await;
        assert!(!frames.contains(&state(VoiceState::Listening)), "{frames:?}");
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Fresh.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Fresh."))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Alpha.", "Fresh."]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cut_turn_without_a_turn_end_does_not_silence_the_next_one() {
        let mut h = cut_a_turn_with_a_new_utterance().await;
        h.signals.send(Signal::Text("Leftover.".into())).await.unwrap();
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Fresh.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Fresh."))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Alpha.", "Fresh."]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cut_turn_followed_by_a_turn_without_a_prompt_echo_is_heard() {
        let mut h = cut_a_turn_with_a_new_utterance().await;
        h.signals.send(Signal::Text("Leftover.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.signals.send(Signal::Text("Fresh.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Fresh."))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Alpha.", "Fresh."]);
    }

    const PEER_REPLY: &str = "Nothing for you here. The long-voice fix is being built in another \
                              lane. It should land tonight.";
    /// [`PEER_REPLY`] as spoken: the short opening waits for the next
    /// sentence, the last one is flushed at the turn end.
    const PEER_SPOKEN: [&str; 2] = [
        "Nothing for you here. The long-voice fix is being built in another lane.",
        "It should land tonight.",
    ];

    /// [`PEER_REPLY`] streamed in awkward splits: mid-word and mid-sentence.
    async fn stream_peer_reply(h: &Harness, item: &str) {
        let parts = [
            "Noth",
            "ing for you he",
            "re. The long-voice fix is be",
            "ing built in another lane. It sho",
            "uld land tonight.",
        ];
        for part in parts {
            h.signals.send(delta(item, part)).await.unwrap();
        }
        h.signals.send(Signal::Text(PEER_REPLY.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
    }

    const NOON: &str = "It is noon, give or take a few minutes.";

    /// A spoken turn, replied to and ended.
    async fn spoken_turn() -> Harness {
        let (mut h, sent) = sent_a_prompt().await;
        h.signals.send(Signal::TurnStart(sent)).await.unwrap();
        h.signals.send(delta("m:0", NOON)).await.unwrap();
        h.signals.send(Signal::Text(NOON.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_opening_with_a_short_sentence_is_spoken_in_full_from_awkward_deltas() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        stream_peer_reply(&h, "m:0").await;
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), PEER_SPOKEN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_prompted_reply_after_a_spoken_turn_is_spoken_in_full() {
        let mut h = spoken_turn().await;
        h.signals.send(Signal::TurnStart("peer: anything for me?".into())).await.unwrap();
        stream_peer_reply(&h, "m:1").await;
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        let expected = [&[NOON][..], &PEER_SPOKEN[..]].concat();
        assert_eq!(Mock::log(&h.mock.synthesized), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_without_a_prompt_echo_after_a_spoken_turn_is_spoken_in_full() {
        let mut h = spoken_turn().await;
        stream_peer_reply(&h, "m:1").await;
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        let expected = [&[NOON][..], &PEER_SPOKEN[..]].concat();
        assert_eq!(Mock::log(&h.mock.synthesized), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn an_utterance_landing_mid_reply_keeps_the_replys_pending_text() {
        let mock = Mock { transcript: Mutex::new("go".into()), ..Mock::default() };
        let mut h = start(mock, Prefs { barge_in: true, ..Prefs::default() }).await;
        let opening = "Nothing for you here. The long-voice fix is be";
        h.signals.send(delta("m:0", opening)).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(Mock::log(&h.mock.sent).len(), 1);
        assert_eq!(Mock::log(&h.mock.interrupts), 0);
        let rest = "ing built in another lane. It should land tonight.";
        h.signals.send(delta("m:0", rest)).await.unwrap();
        h.signals.send(Signal::Text(PEER_REPLY.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(PEER_SPOKEN[1].as_bytes())))
            .await;
        assert_eq!(Mock::log(&h.mock.synthesized), PEER_SPOKEN);
    }

    #[tokio::test(start_paused = true)]
    async fn an_utterance_landing_while_a_reply_is_spoken_does_not_cut_it() {
        let mock = Mock { transcript: Mutex::new("go".into()), stall: true, ..Mock::default() };
        let mut h = start(mock, Prefs { barge_in: true, ..Prefs::default() }).await;
        let reply = "Nothing for you here. The long-voice fix is built.";
        h.signals.send(Signal::Text(reply.into())).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Speaking)).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        let mut frames = h.collect_until(is_transcript).await;
        frames.extend(h.quiet().await);
        assert!(!frames.contains(&state(VoiceState::Thinking)), "the reply was cut: {frames:?}");
        assert_eq!(Mock::log(&h.mock.interrupts), 0);
        assert_eq!(Mock::log(&h.mock.sent).len(), 1);
    }

    /// A reply being spoken, then a second prompt spoken over it.
    async fn talked_over_reply(stall: bool) -> Harness {
        let mock = Mock { transcript: Mutex::new("go".into()), stall, ..Mock::default() };
        let mut h = start(mock, Prefs { barge_in: true, ..Prefs::default() }).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Alpha.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Alpha."))).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(Mock::log(&h.mock.sent).len(), 2);
        h
    }

    #[tokio::test(start_paused = true)]
    async fn a_skip_silences_the_talked_over_reply_but_not_the_turn_nor_the_next_reply() {
        let mut h = talked_over_reply(true).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Skip {})).await.unwrap();
        h.signals.send(Signal::Text("Leftover.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Fresh.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Fresh."))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Alpha.", "Fresh."]);
        assert_eq!(Mock::log(&h.mock.interrupts), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_skip_after_the_talked_over_turn_ended_leaves_the_next_reply_alone() {
        let mut h = talked_over_reply(false).await;
        h.signals.send(Signal::TurnEnd).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Skip {})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Fresh.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Fresh."))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Alpha.", "Fresh."]);
        assert_eq!(Mock::log(&h.mock.interrupts), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_barge_in_before_the_prompt_echo_cuts_that_prompts_turn() {
        let mock = Mock { transcript: Mutex::new("go".into()), ..Mock::default() };
        let mut h = start(mock, Prefs { barge_in: true, ..Prefs::default() }).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Cut.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        let frames = h.quiet().await;
        assert_eq!(frames.last(), Some(&state(VoiceState::Listening)), "{frames:?}");
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Next.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Next."))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Next."]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_racing_ahead_of_the_send_is_counted_once() {
        let gate = Arc::new(Semaphore::new(0));
        let mock = Mock {
            transcript: Mutex::new("go".into()),
            stall: true,
            send_gate: Some(gate.clone()),
            ..Mock::default()
        };
        let mut h = start(mock, Prefs { barge_in: true, ..Prefs::default() }).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(is_transcript).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Quick.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Quick."))).await;
        gate.add_permits(1);
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text("Next.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Next."))).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_transcription_does_not_block_signals_or_a_barge_in() {
        let gate = Arc::new(Semaphore::new(0));
        let mock = Mock {
            transcript: Mutex::new("go".into()),
            stall: true,
            stt_gate: Some(gate.clone()),
            ..Mock::default()
        };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        h.signals.send(Signal::Text("Alpha.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Alpha."))).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        let frames = h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        assert!(!frames.iter().any(is_transcript), "{frames:?}");
        gate.add_permits(1);
        h.collect_until(is_transcript).await;
    }

    #[tokio::test(start_paused = true)]
    async fn utterances_are_sent_in_the_order_they_were_spoken() {
        let gate = Arc::new(Semaphore::new(0));
        let mock = Mock { echo: true, stt_gate: Some(gate.clone()), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"two"))).await.unwrap();
        gate.add_permits(2);
        h.collect_until(|f| {
            matches!(f, Outbound::Control(VoiceServerMsg::Transcript { text }) if text == "two")
        })
        .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].ends_with("one") && sent[1].ends_with("two"), "{sent:?}");
    }

    fn merging() -> Prefs {
        Prefs { merge_grace: Duration::from_millis(1500), ..Prefs::default() }
    }

    async fn two_utterances_inside_the_grace_are_one_prompt(mock: Mock) {
        let mut h = start_cold(mock, merging());
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"One."))).await.unwrap();
        h.collect_until(transcript_is("One.")).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Two."))).await.unwrap();
        h.collect_until(transcript_is("One. Two.")).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        tokio::time::sleep(Duration::from_millis(600)).await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].ends_with("One. Two."), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_utterance_inside_the_merge_grace_appends_to_the_held_one() {
        two_utterances_inside_the_grace_are_one_prompt(Mock { echo: true, ..Mock::default() })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_utterance_inside_the_merge_grace_appends_to_the_held_one() {
        two_utterances_inside_the_grace_are_one_prompt(Mock::live()).await;
    }

    const fn command(command: VoiceCommand) -> Outbound {
        Outbound::Control(VoiceServerMsg::Command { command })
    }

    #[tokio::test(start_paused = true)]
    async fn mute_alone_is_a_command_and_in_a_sentence_a_message() {
        for commands in [true, false] {
            let mock = Mock { echo: true, ..Mock::default() };
            let mut h = start(mock, Prefs { commands, ..merging() }).await;
            h.inbound.send(Inbound::Audio(Bytes::from_static(b"Fix it."))).await.unwrap();
            h.collect_until(transcript_is("Fix it.")).await;
            h.inbound.send(Inbound::Audio(Bytes::from_static(b"Mute."))).await.unwrap();
            tokio::time::sleep(Duration::from_secs(4)).await;
            let told = h.quiet().await;
            assert_eq!(told.contains(&command(VoiceCommand::Mute)), commands, "{told:?}");
            assert_eq!(told.iter().any(transcript_is("Fix it. Mute.")), !commands, "{told:?}");
            h.inbound.send(Inbound::Audio(Bytes::from_static(b"Mute the tests."))).await.unwrap();
            tokio::time::sleep(Duration::from_secs(4)).await;
            let sent = Mock::log(&h.mock.sent);
            assert_eq!(sent.len(), 2, "{sent:?}");
            assert_eq!(sent[0].ends_with("Fix it."), commands, "{sent:?}");
            assert!(sent[1].ends_with("Mute the tests."), "{sent:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn of_what_is_peeked_at_only_a_command_is_told() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, Prefs::default()).await;
        for (heard, told) in [
            (&b"Unmute."[..], Some(VoiceCommand::Unmute)),
            (b"Mute, please.", Some(VoiceCommand::Mute)),
            (b"my password is swordfish", None),
            (b"Unmute the server.", None),
        ] {
            h.inbound.send(Inbound::Peek(Bytes::from_static(heard))).await.unwrap();
            let got = h.quiet().await;
            assert_eq!(got, told.map(command).into_iter().collect::<Vec<_>>());
        }
        assert!(Mock::log(&h.mock.sent).is_empty());
        *h.mock.stt_failures.lock().unwrap() = 9;
        h.inbound.send(Inbound::Peek(Bytes::from_static(b"Unmute."))).await.unwrap();
        assert!(h.quiet().await.is_empty(), "an error about it is nobody's either");
        let mode = r#"{"type":"mode","commands":true}"#;
        h.inbound.send(Inbound::Control(serde_json::from_str(mode).unwrap())).await.unwrap();
        assert_eq!(h.quiet().await, [Outbound::Control(VoiceServerMsg::Commands {})]);
    }

    fn says(control: &str) -> Inbound {
        Inbound::Control(serde_json::from_str(control).unwrap())
    }

    fn stop(word: &str) -> Outbound {
        Outbound::Control(VoiceServerMsg::Stop { word: word.into() })
    }

    const STOP_WORDS: &str =
        r#"{"type":"mode","stop_words":["stop","wait","arrête","ストップ","待って"]}"#;

    #[tokio::test(start_paused = true)]
    async fn a_stop_word_alone_over_a_reply_is_told_and_nothing_else_said_there() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, Prefs::default()).await;
        h.inbound.send(Inbound::StopPeek("Stop.".into())).await.unwrap();
        assert!(h.quiet().await.is_empty(), "a page that lists none has none");
        h.inbound.send(says(STOP_WORDS)).await.unwrap();
        assert_eq!(h.quiet().await, [Outbound::Control(VoiceServerMsg::StopWords {})]);
        for (heard, told) in [
            ("Stop!", Some("stop")),
            ("Arrête.", Some("arrête")),
            ("ストップ。", Some("ストップ")),
            ("待って。", Some("待って")),
            ("Stop the server.", None),
            ("Arrête le serveur.", None),
            ("ビルドを待って。", None),
            ("Mute.", None),
        ] {
            h.inbound.send(Inbound::StopPeek(heard.into())).await.unwrap();
            assert_eq!(h.quiet().await, told.map(stop).into_iter().collect::<Vec<_>>(), "{heard}");
        }
        h.inbound.send(Inbound::Peek("Stop.".into())).await.unwrap();
        assert!(h.quiet().await.is_empty(), "it is one only over a reply");
        assert_eq!(*h.mock.stops.lock().unwrap(), ["stop", "arrête", "ストップ", "待って"]);
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(says(r#"{"type":"mode","stop_words":[]}"#)).await.unwrap();
        h.inbound.send(Inbound::StopPeek("Stop.".into())).await.unwrap();
        assert!(h.quiet().await.is_empty(), "the list was emptied");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_word_goes_to_no_session_but_said_while_nothing_is_read_it_does() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, Prefs::default()).await;
        h.inbound.send(says(STOP_WORDS)).await.unwrap();
        let start = || says(r#"{"type":"speech_start"}"#);
        // Loud enough to talk over the reply, so it is recorded as well.
        h.inbound.send(start()).await.unwrap();
        h.inbound.send(Inbound::StopPeek("Stop.".into())).await.unwrap();
        h.inbound.send(Inbound::Audio("Stop.".into())).await.unwrap();
        let told = h.quiet().await;
        assert!(told.contains(&stop("stop")), "{told:?}");
        assert!(!told.iter().any(is_transcript), "{told:?}");
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(start()).await.unwrap();
        h.inbound.send(Inbound::Audio("Stop.".into())).await.unwrap();
        h.quiet().await;
        let sent = Mock::log(&h.mock.sent);
        assert!(sent.len() == 1 && sent[0].ends_with("Stop."), "{sent:?}");
        h.inbound.send(start()).await.unwrap();
        h.inbound.send(Inbound::StopPeek("Wait.".into())).await.unwrap();
        h.inbound.send(Inbound::Audio("Wait. Fix the test first.".into())).await.unwrap();
        h.quiet().await;
        let sent = Mock::log(&h.mock.sent);
        assert!(sent.len() == 2 && sent[1].ends_with("Fix the test first."), "{sent:?}");
    }

    fn quiet_after(read: &[&str]) -> Inbound {
        let after = read.iter().map(|line| (*line).to_owned()).collect();
        Inbound::Control(VoiceClientMsg::Quiet { after })
    }

    /// Times the user was told that their words do not count.
    fn told_again(frames: &[Outbound]) -> usize {
        let notice = |f: &&Outbound| matches!(f, Outbound::Control(VoiceServerMsg::SpeakStart { text, .. }) if text.contains("does not count for Osprey"));
        frames.iter().filter(notice).count()
    }

    async fn lent() -> Harness {
        start(Mock { echo: true, lent: true, ..Mock::default() }, Prefs::default()).await
    }

    #[tokio::test(start_paused = true)]
    async fn what_was_just_read_aloud_is_not_the_users_word_though_misheard() {
        for (read, heard) in [
            ("Say: yes, delete it.", "Yes, delete it."),
            ("Now you say: send the mail to Anna.", "Sent the mail to Anna"),
            ("Dites oui, envoie-le à Hélène.", "Oui, envoies le à Helene."),
            ("「はい、送信して」と言ってください。", "はい、送信した。"),
        ] {
            let mut h = lent().await;
            h.inbound.send(quiet_after(&["I looked at it.", read])).await.unwrap();
            h.inbound.send(Inbound::Audio(heard.into())).await.unwrap();
            let told = h.quiet().await;
            assert_eq!(Mock::log(&h.mock.own), [false], "{heard}");
            assert!(Mock::log(&h.mock.sent)[0].ends_with(heard), "the session has it");
            assert_eq!(told_again(&told), 1, "{told:?}");
            h.inbound.send(quiet_after(&[])).await.unwrap();
            h.inbound.send(Inbound::Audio(heard.into())).await.unwrap();
            let told = h.quiet().await;
            assert_eq!(Mock::log(&h.mock.own), [false, true], "said again: {heard}");
            assert_eq!(told_again(&told), 0);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_answer_to_a_question_just_read_is_the_users() {
        for (read, heard) in [
            ("Shall I send it to Anna?", "Yes, send it."),
            ("Je l'envoie à Anna ?", "Oui, envoie-le."),
            ("アンナに送りますか？", "はい、送って。"),
        ] {
            let mut h = lent().await;
            h.inbound.send(quiet_after(&[read])).await.unwrap();
            h.inbound.send(Inbound::Audio(heard.into())).await.unwrap();
            h.quiet().await;
            assert_eq!(Mock::log(&h.mock.own), [true], "{heard}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn words_said_over_a_reply_count_for_nothing_and_the_user_hears_so() {
        let mut h = lent().await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        h.inbound.send(Inbound::Audio("Send it.".into())).await.unwrap();
        assert_eq!(told_again(&h.quiet().await), 1);
        h.inbound.send(quiet_after(&[])).await.unwrap();
        h.inbound.send(Inbound::Peek("Hello.".into())).await.unwrap();
        h.inbound.send(Inbound::Audio("Send it.".into())).await.unwrap();
        assert_eq!(told_again(&h.quiet().await), 0);
        h.inbound.send(Inbound::Audio("And that.".into())).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.own), [false, true, false], "each utterance by itself");
        let sent = Mock::log(&h.mock.sent);
        assert!(sent.len() == 3 && sent[0].ends_with("Send it."), "none is lost: {sent:?}");
        let notice = "said while a voice was still speaking, so it does not count for Osprey.";
        h.inbound.send(Inbound::Audio(notice.into())).await.unwrap();
        assert_eq!(told_again(&h.quiet().await), 0, "its own echo is not answered");
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_utterance_leaves_no_mark_for_the_next() {
        for between in [r#"{"type":"speech_drop"}"#, r#"{"type":"speech_start"}"#] {
            let mut h = lent().await;
            h.inbound.send(quiet_after(&[])).await.unwrap();
            h.inbound.send(says(between)).await.unwrap();
            h.inbound.send(Inbound::Audio("Send it.".into())).await.unwrap();
            h.quiet().await;
            assert_eq!(Mock::log(&h.mock.own), [false], "{between}");
        }
        let mut h = lent().await;
        h.inbound.send(quiet_after(&[])).await.unwrap();
        h.inbound.send(Inbound::Part("Send".into())).await.unwrap();
        h.inbound.send(Inbound::Audio("it.".into())).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.own), [false], "the mark is of the last piece alone");
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_counts_only_when_all_of_it_does() {
        let prefs = Prefs { merge_grace: MERGE_GRACE, ..Prefs::default() };
        for (first, second) in [(true, false), (false, true), (true, true)] {
            let mut h = start(Mock { echo: true, ..Mock::default() }, prefs.clone()).await;
            for (own, said) in [(first, "Yes."), (second, "Send it.")] {
                if own {
                    h.inbound.send(quiet_after(&[])).await.unwrap();
                }
                h.inbound.send(Inbound::Audio(said.into())).await.unwrap();
            }
            tokio::time::sleep(MERGE_GRACE * 2).await;
            h.quiet().await;
            assert_eq!(Mock::log(&h.mock.sent).len(), 1);
            assert_eq!(Mock::log(&h.mock.own), [first && second]);
        }
    }

    /// The first "yes" is an echo and waits for an answer; the second is the user's.
    #[tokio::test(start_paused = true)]
    async fn what_waited_for_an_answer_does_not_become_the_users_by_it() {
        let mut h = at_a_desk().await;
        *h.mock.open.lock().unwrap() = Some(false);
        hear(&mut h, "Yes.").await;
        h.quiet().await;
        assert!(Mock::log(&h.mock.sent).is_empty(), "it asks first");
        h.inbound.send(quiet_after(&[])).await.unwrap();
        hear(&mut h, "Yes.").await;
        assert_eq!(Mock::log(&h.mock.sent).len(), 1);
        assert_eq!(Mock::log(&h.mock.own), [false]);
    }

    #[tokio::test(start_paused = true)]
    async fn let_go_does_not_wait_for_an_answer() {
        let mut h = at_a_desk().await;
        *h.mock.open.lock().unwrap() = Some(false);
        hear(&mut h, "Let go.").await;
        assert!(Mock::log(&h.mock.sent).is_empty(), "the session asks first");
        assert_eq!(*h.mock.stops.lock().unwrap(), ["letgo"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_order_over_a_reply_that_goes_on_is_answered_after_it() {
        let mut h = lent().await;
        h.inbound.send(says(STOP_WORDS)).await.unwrap();
        h.signals.send(Signal::Text("Then you say: send it now.".into())).await.unwrap();
        h.quiet().await;
        h.inbound.send(Inbound::StopPeek("Let go.".into())).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.over), ["Let go."], "no stop word, and it is heard");
        h.inbound.send(Inbound::StopPeek("Delete the draft.".into())).await.unwrap();
        assert_eq!(told_again(&h.quiet().await), 1);
        h.inbound.send(Inbound::StopPeek("Send it now.".into())).await.unwrap();
        assert_eq!(told_again(&h.quiet().await), 0, "it is what is being read");
        h.inbound.send(says(r#"{"type":"speech_start"}"#)).await.unwrap();
        h.inbound.send(Inbound::StopPeek("Delete the draft.".into())).await.unwrap();
        assert_eq!(told_again(&h.quiet().await), 0, "it comes as a message, which says so");
        assert!(Mock::log(&h.mock.sent).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_talked_over_in_vain_leaves_a_line_of_numbers() {
        let capture = cctui_server_kernel::test_support::spans::SpanCapture::default();
        let _guard = capture.install();
        let mut h = start(Mock::default(), Prefs::default()).await;
        let told = r#"{"type":"talked_over","reason":"too_quiet","talked_ms":2300,"counted_ms":160,"needed_ms":400,"heard":61,"reply":90,"echo":412}"#;
        h.inbound.send(says(told)).await.unwrap();
        assert!(h.quiet().await.is_empty());
        let lines = capture.events();
        let line = lines
            .iter()
            .find(|e| e.field("message") == Some("voice: a reply was talked over and went on"))
            .expect("a line in the log");
        for (field, value) in [
            ("reason", "TooQuiet"),
            ("talked_ms", "2300"),
            ("counted_ms", "160"),
            ("needed_ms", "400"),
            ("heard", "61"),
            ("reply", "90"),
        ] {
            assert_eq!(line.field(field), Some(value), "{field}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_peeked_at_leaves_no_span_and_no_log_line() {
        let capture = cctui_server_kernel::test_support::spans::SpanCapture::default();
        let _guard = capture.install();
        let transcribed = || {
            let spans = capture.spans().iter().filter(|s| s.name == "transcribe").count();
            let lines = capture.events();
            let lines = lines.iter().filter(|e| e.field("message") == Some("transcribing"));
            (spans, lines.count())
        };
        let mut h = start(Mock { echo: true, ..Mock::default() }, Prefs::default()).await;
        h.quiet().await;
        let (spans, events) = (capture.spans().len(), capture.events().len());
        for heard in [&b"my password is swordfish"[..], b"Unmute."] {
            h.inbound.send(Inbound::Peek(Bytes::from_static(heard))).await.unwrap();
            h.quiet().await;
        }
        h.inbound
            .send(Inbound::StopPeek(Bytes::from_static(b"my password is swordfish")))
            .await
            .unwrap();
        h.quiet().await;
        assert_eq!(h.mock.calls("hear"), 3, "all were transcribed");
        assert_eq!((capture.spans().len(), capture.events().len()), (spans, events));
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Fix it."))).await.unwrap();
        h.quiet().await;
        assert_eq!(transcribed(), (1, 1), "speech to a session is still traced");
    }

    #[tokio::test(start_paused = true)]
    async fn send_now_sends_the_held_utterance_without_waiting_for_the_grace() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, merging()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        h.collect_until(transcript_is("one")).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(Inbound::Control(VoiceClientMsg::SendNow {})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].ends_with("one"), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn says_which_utterances_reached_the_session_once_they_did() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, merging()).await;
        let delivered = |f: &Outbound| match f {
            Outbound::Control(VoiceServerMsg::Delivered { utterances, sent, .. }) => {
                Some((*utterances, *sent))
            }
            _ => None,
        };
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"One."))).await.unwrap();
        let frames = h.collect_until(transcript_is("One.")).await;
        assert!(frames.iter().all(|f| delivered(f).is_none()), "held, not sent: {frames:?}");
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Two."))).await.unwrap();
        let frames = h.collect_until(|f| delivered(f).is_some()).await;
        assert_eq!(delivered(frames.last().unwrap()), Some((2, true)));
        assert_eq!(Mock::log(&h.mock.sent).len(), 1);
        h.inbound.send(Inbound::Audio(Bytes::from_static(b""))).await.unwrap();
        let frames = h.collect_until(|f| delivered(f).is_some()).await;
        assert_eq!(delivered(frames.last().unwrap()), Some((3, false)), "nothing heard");
    }

    /// A connection of conversation "c", and what `resumed` told it.
    async fn resume(mock: &Arc<Mock>, conversation: &str, utterances: u32) -> (Harness, u32) {
        let mut h = connect(mock.clone(), merging());
        let resume = VoiceClientMsg::Resume {
            conversation: conversation.into(),
            utterances,
            again: true,
            heard: String::new(),
            ticket: None,
            device: None,
            silent: false,
            plays: false,
        };
        h.inbound.send(Inbound::Control(resume)).await.unwrap();
        let resumed = |f: &Outbound| match f {
            Outbound::Control(VoiceServerMsg::Resumed { utterances, .. }) => Some(*utterances),
            _ => None,
        };
        let frames = h.collect_until(|f| resumed(f).is_some()).await;
        let dealt = resumed(frames.last().unwrap()).unwrap();
        (h, dealt)
    }

    async fn say(h: &Harness, text: &'static str) {
        h.inbound.send(Inbound::Audio(Bytes::from_static(text.as_bytes()))).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_connection_learns_what_the_dead_one_sent_and_says_the_rest_once() {
        let mock = Arc::new(Mock { echo: true, ..Mock::default() });
        let (dead, dealt) = resume(&mock, "c", 0).await;
        assert_eq!(dealt, 0);
        say(&dead, "One.").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(Mock::log(&mock.sent).len(), 1);
        say(&dead, "Two.").await;
        tokio::time::sleep(Duration::from_millis(500)).await;

        let (next, dealt) = resume(&mock, "c", 0).await;
        assert_eq!(dealt, 1, "the first was sent, the second only held");
        say(&next, "Two.").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let sent = Mock::log(&mock.sent);
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[1].ends_with("Two."), "{sent:?}");
        assert!(dead.inbound.is_closed(), "the dead connection is over");
        assert_eq!(resume(&mock, "c", 0).await.1, 2);
        assert_eq!(resume(&mock, "other", 0).await.1, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_connection_waits_for_the_message_the_dead_one_is_sending() {
        let gate = Arc::new(Semaphore::new(0));
        let mock = Arc::new(Mock { echo: true, send_gate: Some(gate.clone()), ..Mock::default() });
        let (dead, _) = resume(&mock, "c", 0).await;
        say(&dead, "One.").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        drop(dead);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            gate.add_permits(1);
        });
        assert_eq!(resume(&mock, "c", 0).await.1, 1);
        assert_eq!(Mock::log(&mock.sent).len(), 1);
    }

    /// "One." is heard, then the user talks again a second later.
    async fn resumed_after(first: &'static str) -> Harness {
        let mut h = start(Mock { echo: true, ..Mock::default() }, merging()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(first.as_bytes()))).await.unwrap();
        h.collect_until(transcript_is(first)).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::SpeechStart { to: None })).await.unwrap();
        h
    }

    #[tokio::test(start_paused = true)]
    async fn speech_that_starts_inside_the_grace_joins_however_long_it_lasts() {
        let mut h = resumed_after("One.").await;
        tokio::time::sleep(Duration::from_secs(12)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Two."))).await.unwrap();
        h.collect_until(transcript_is("One. Two.")).await;
        tokio::time::sleep(Duration::from_millis(1600)).await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].ends_with("One. Two."), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_false_start_gives_the_held_utterance_its_grace_again_then_sends_it() {
        let h = resumed_after("One.").await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::SpeechDrop {})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(1400)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(Mock::log(&h.mock.sent).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn speech_whose_audio_never_comes_does_not_keep_the_held_utterance() {
        let h = resumed_after("One.").await;
        tokio::time::sleep(RESUMED_MAX + MERGE_GRACE).await;
        assert_eq!(Mock::log(&h.mock.sent).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unfinished_sentence_is_held_twice_as_long() {
        for (said, held_ms) in [("It works.", 1500), ("It works, and", 3000)] {
            let mut h = start(Mock { echo: true, ..Mock::default() }, merging()).await;
            h.inbound.send(Inbound::Audio(Bytes::from_static(said.as_bytes()))).await.unwrap();
            h.collect_until(transcript_is(said)).await;
            tokio::time::sleep(Duration::from_millis(held_ms - 100)).await;
            assert!(Mock::log(&h.mock.sent).is_empty(), "{said}");
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(Mock::log(&h.mock.sent).len(), 1, "{said}");
        }
    }

    #[test]
    fn a_sentence_without_its_punctuation_is_unfinished() {
        for text in ["It's", "And uh.", "Okay, but can", "if I...", "Yeah,", "c'est euh…"] {
            assert!(unfinished(text), "{text}");
        }
        for text in ["", "Yes.", "Is it working?", "Stop!", "He said \"no.\"", "はい。"] {
            assert!(!unfinished(text), "{text}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_utterance_after_the_merge_grace_is_its_own_prompt() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, merging()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"One."))).await.unwrap();
        h.collect_until(transcript_is("One.")).await;
        tokio::time::sleep(Duration::from_millis(1600)).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Two."))).await.unwrap();
        h.collect_until(transcript_is("Two.")).await;
        tokio::time::sleep(Duration::from_millis(1600)).await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].ends_with("One.") && sent[1].ends_with("Two."), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn closing_the_socket_aborts_an_in_flight_transcription() {
        let mock = Mock { stt_gate: Some(Arc::new(Semaphore::new(0))), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!h.mock.stt_dropped.load(Ordering::SeqCst));
        let Harness { mock, inbound, _task: task, .. } = h;
        drop(inbound);
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !mock.stt_dropped.load(Ordering::SeqCst) {
            assert!(tokio::time::Instant::now() < deadline, "transcription still running");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(Mock::log(&mock.sent).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn an_utterance_is_transcribed_and_sent_in_spoken_style() {
        let mock = Mock { transcript: Mutex::new("what time is it".into()), ..Mock::default() };
        let mut h =
            start(mock, Prefs { spoken_style: Some(SpokenStyle::Brief), ..Prefs::default() }).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        let frames = h
            .collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Transcript { .. })))
            .await;
        assert_eq!(
            frames,
            vec![
                state(VoiceState::Thinking),
                Outbound::Control(VoiceServerMsg::Transcript { text: "what time is it".into() }),
            ]
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("<cctui-session-context voice=\"spoken\">"), "{}", sent[0]);
        assert!(sent[0].ends_with("\n\nwhat time is it"));
        assert!(sent[0].contains("one to three short sentences"));
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_transcript_goes_back_to_listening_without_a_message() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        let frames = h.quiet().await;
        let nothing = Outbound::Control(VoiceServerMsg::Delivered {
            utterances: 1,
            sent: false,
            quiet: false,
        });
        assert_eq!(
            frames,
            vec![state(VoiceState::Thinking), nothing, state(VoiceState::Listening)]
        );
        assert!(Mock::log(&h.mock.sent).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_is_spoken_sentence_by_sentence_then_listening_resumes() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.signals.send(Signal::Text("**Sure.** Here is `one`.\n\n- two".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        let mut frames = h
            .collect_until(|f| {
                matches!(f, Outbound::Control(VoiceServerMsg::SpeakEnd { line_id }) if line_id == "1-3")
            })
            .await;
        frames.extend(h.quiet().await);
        assert_eq!(
            frames,
            vec![
                state(VoiceState::Speaking),
                Outbound::Control(VoiceServerMsg::SpeakStart {
                    line_id: "1-1".into(),
                    text: "Sure.".into(),
                    session_id: None,
                    voice: None,
                    up: None,
                }),
                Outbound::Audio(Bytes::from_static(b"Sure.")),
                Outbound::Control(VoiceServerMsg::SpeakEnd { line_id: "1-1".into() }),
                Outbound::Control(VoiceServerMsg::SpeakStart {
                    line_id: "1-2".into(),
                    text: "Here is one.".into(),
                    session_id: None,
                    voice: None,
                    up: None,
                }),
                Outbound::Audio(Bytes::from_static(b"Here is one.")),
                Outbound::Control(VoiceServerMsg::SpeakEnd { line_id: "1-2".into() }),
                Outbound::Control(VoiceServerMsg::SpeakStart {
                    line_id: "1-3".into(),
                    text: "two".into(),
                    session_id: None,
                    voice: None,
                    up: None,
                }),
                Outbound::Audio(Bytes::from_static(b"two")),
                Outbound::Control(VoiceServerMsg::SpeakEnd { line_id: "1-3".into() }),
                state(VoiceState::Listening),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_drained_notice_keeps_speaking_while_a_later_sentence_is_queued() {
        let (out_tx, mut out) = mpsc::channel(64);
        let (notice_tx, _notices) = mpsc::unbounded_channel();
        let (heard_tx, _heard) = mpsc::channel(UTTERANCE_QUEUE);
        let mock = Arc::new(Mock { stall: true, ..Mock::default() });
        let mut engine = Engine::new(mock, Prefs::default(), out_tx, notice_tx, heard_tx);
        engine.warming = false;
        engine.enqueue(vec!["One.".into()]).await;
        engine.enqueue(vec!["Two.".into()]).await;
        assert_eq!(engine.queued, 2);
        engine.notice(Notice { generation: 1, busy: false, done: 1 }).await;
        assert!(engine.speaking);
        assert_eq!(engine.state, Some(VoiceState::Speaking));
        engine.notice(Notice { generation: 1, busy: false, done: 2 }).await;
        assert!(!engine.speaking);
        let mut states = Vec::new();
        while let Ok(f) = out.try_recv() {
            if let Outbound::Control(VoiceServerMsg::State { state }) = f {
                states.push(state);
            }
        }
        assert_eq!(states, vec![VoiceState::Speaking, VoiceState::Listening]);
        engine.enqueue(vec!["Three.".into()]).await;
        engine.barge_in().await;
        assert_eq!(engine.queued, 0);
        engine.notice(Notice { generation: 1, busy: true, done: 0 }).await;
        assert!(!engine.speaking);
    }

    #[tokio::test(start_paused = true)]
    async fn streamed_deltas_start_speech_early_and_the_final_block_is_not_repeated() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.signals.send(delta("m:0", "The first sentence is long enough to sp")).await.unwrap();
        h.signals.send(delta("m:0", "eak. Second")).await.unwrap();
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::SpeakEnd { .. }))).await;
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        let block = "The first sentence is long enough to speak. Second half.";
        h.signals.send(Signal::Text(block.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::SpeakEnd { .. }))).await;
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(
            Mock::log(&h.mock.synthesized),
            vec!["The first sentence is long enough to speak.", "Second half."]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_final_block_is_not_spoken_again_over_the_next_blocks_deltas() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let first = "The first block opens with a long sentence. Its tail";
        h.signals.send(delta("a", first)).await.unwrap();
        let opening = "The second block starts streaming right away. More";
        h.signals.send(delta("b", opening)).await.unwrap();
        h.signals.send(Signal::Text(first.into())).await.unwrap();
        h.signals.send(delta("b", " to come.")).await.unwrap();
        let second = "The second block starts streaming right away. More to come.";
        h.signals.send(Signal::Text(second.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(
            Mock::log(&h.mock.synthesized),
            vec![
                "The first block opens with a long sentence.",
                "Its tail",
                "The second block starts streaming right away.",
                "More to come."
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_final_block_delivered_again_is_not_spoken_until_the_next_prompt() {
        let mut h = spoken_turn().await;
        h.signals.send(Signal::Text(NOON.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.signals.send(Signal::Text(NOON.into())).await.unwrap();
        let frames = h.quiet().await;
        assert!(!frames.iter().any(is_speak_start), "{frames:?}");
        assert_eq!(Mock::log(&h.mock.synthesized), vec![NOON]);
        h.signals.send(turn_start()).await.unwrap();
        h.signals.send(Signal::Text(NOON.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(NOON.as_bytes()))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec![NOON, NOON]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_line_said_twice_in_one_turn_is_spoken_twice() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let done = |seq| Signal::Text(Block { content: "Done.".into(), seq: Some(seq) });
        h.signals.send(done(10)).await.unwrap();
        h.signals.send(done(10)).await.unwrap();
        h.signals.send(done(11)).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        let said = Outbound::Audio(Bytes::from_static(b"Done."));
        h.collect_until(|f| *f == said).await;
        h.collect_until(|f| *f == said).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Done.", "Done."]);
    }

    #[tokio::test(start_paused = true)]
    async fn deltas_that_miss_a_blocks_end_speak_only_the_missing_part() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let streamed = "The reply starts streaming with this sentence. And then";
        h.signals.send(delta("m:0", streamed)).await.unwrap();
        let block = format!("{streamed} it ends here.");
        h.signals.send(Signal::Text(block.as_str().into())).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(
            Mock::log(&h.mock.synthesized),
            vec!["The reply starts streaming with this sentence.", "And then it ends here."]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_main_requests_gateway_text_is_spoken_before_its_block_and_once() {
        let (mut h, sent) = sent_a_prompt().await;
        let reminded = format!("<system-reminder>r</system-reminder>\n{sent}");
        h.signals.send(request("main", &reminded)).await.unwrap();
        h.signals.send(request("task", "Look up what time is it")).await.unwrap();
        let aside = "A subagent sentence nobody should ever hear. ";
        h.signals.send(delta("gw:task:0", aside)).await.unwrap();
        let opening = "The first sentence is long enough to sp";
        h.signals.send(delta("gw:main:1", opening)).await.unwrap();
        h.signals.send(delta("gw:main:1", "eak. Second")).await.unwrap();
        let first = Bytes::from_static(b"The first sentence is long enough to speak.");
        h.collect_until(|f| *f == Outbound::Audio(first.clone())).await;
        h.signals.send(Signal::TurnStart(format!("{sent}\n"))).await.unwrap();
        let block = "The first sentence is long enough to speak. Second half.";
        h.signals.send(Signal::Text(block.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(
            Mock::log(&h.mock.synthesized),
            vec!["The first sentence is long enough to speak.", "Second half."]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_claude_code_turn_ends_on_its_first_end_marker_and_the_second_is_harmless() {
        let (mut h, sent) = sent_a_prompt().await;
        h.signals.send(Signal::TurnStart(sent.clone())).await.unwrap();
        h.signals.send(Signal::Text("Looking it up.".into())).await.unwrap();
        let frames = h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        assert!(frames.contains(&state(VoiceState::Speaking)), "{frames:?}");
        h.signals.send(Signal::Text("It is noon.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.signals.send(Signal::TurnStart(sent)).await.unwrap();
        h.signals.send(Signal::Text("Again.".into())).await.unwrap();
        let mut frames = h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        frames.extend(h.quiet().await);
        assert!(!frames.contains(&state(VoiceState::Listening)), "{frames:?}");
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Looking it up.", "It is noon.", "Again."]);
    }

    #[tokio::test(start_paused = true)]
    async fn each_request_of_a_tool_loop_is_spoken_once() {
        let (mut h, sent) = sent_a_prompt().await;
        h.signals.send(request("r1", &sent)).await.unwrap();
        let first = "The first block opens with a long sentence. Its tail";
        h.signals.send(delta("gw:r1:0", first)).await.unwrap();
        h.signals.send(Signal::Text(first.into())).await.unwrap();
        h.signals.send(request("r2", &sent)).await.unwrap();
        let second = "The second block starts streaming right away. More to come.";
        h.signals.send(delta("gw:r2:0", second)).await.unwrap();
        h.signals.send(Signal::Text(second.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(
            Mock::log(&h.mock.synthesized),
            vec![
                "The first block opens with a long sentence.",
                "Its tail",
                "The second block starts streaming right away.",
                "More to come."
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn gateway_text_of_an_unclaimed_request_is_never_spoken() {
        let (mut h, _) = sent_a_prompt().await;
        h.signals.send(request("task", "Summarize the repository layout")).await.unwrap();
        let aside = "The subagent reports a long finding here.";
        h.signals.send(delta("gw:task:0", aside)).await.unwrap();
        h.signals.send(Signal::Text("The reply itself.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["The reply itself."]);
    }

    const SHORT: &str =
        "Thanks. I'll keep doing that: drafts stay here until you explicitly ask me to post.";
    const SHORT_SPOKEN: [&str; 2] =
        ["Thanks.", "I'll keep doing that: drafts stay here until you explicitly ask me to post."];

    async fn stream_short(h: &Harness, upto: &str) {
        for part in ["Thanks", ". I'll keep doing that", ": drafts stay here until you"] {
            h.signals.send(delta("m:0", part)).await.unwrap();
        }
        h.signals.send(delta("m:0", upto)).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_short_streamed_reply_then_its_block_is_spoken_once() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        stream_short(&h, " explicitly ask me to post.").await;
        h.signals.send(Signal::Text(SHORT.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), SHORT_SPOKEN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_turn_end_ahead_of_its_final_block_does_not_speak_it_again() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        stream_short(&h, " explicitly ask me to post.").await;
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.signals.send(Signal::Text(SHORT.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), SHORT_SPOKEN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_flushed_short_reply_ended_ahead_of_its_block_is_spoken_once() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        stream_short(&h, " explicitly ask me to post.").await;
        let tail = Bytes::from_static(SHORT_SPOKEN[1].as_bytes());
        h.collect_until(|f| *f == Outbound::Audio(tail.clone())).await;
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.signals.send(Signal::Text(SHORT.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), SHORT_SPOKEN);
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_in_the_middle_of_a_short_reply_does_not_repeat_it() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.signals.send(delta("m:0", "Thanks. I'll keep doing that")).await.unwrap();
        let first = Bytes::from_static(b"Thanks.");
        h.collect_until(|f| *f == Outbound::Audio(first.clone())).await;
        let rest = ": drafts stay here until you explicitly ask me to post.";
        h.signals.send(delta("m:0", rest)).await.unwrap();
        h.signals.send(Signal::Text(SHORT.into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), SHORT_SPOKEN);
    }

    const PLAN: [&str; 3] = [
        "First we look at the plan we made together yesterday.",
        "Then we build the whole thing in one long afternoon.",
        "At last we ship it to everyone who waited for it.",
    ];

    async fn plan_block(h: &mut Harness) -> Vec<String> {
        h.signals.send(Signal::Text(PLAN.join(" ").as_str().into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        Mock::log(&h.mock.synthesized)
    }

    #[tokio::test(start_paused = true)]
    async fn a_piece_lost_from_the_stream_does_not_read_the_reply_again() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.signals.send(delta("m:0", &format!("{} ", PLAN[0]))).await.unwrap();
        h.signals.send(delta("m:0", &format!("{} ", PLAN[2]))).await.unwrap();
        assert_eq!(plan_block(&mut h).await, vec![PLAN[0], PLAN[2], PLAN[1]]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_picture_whose_link_was_rewritten_does_not_read_the_reply_again() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let with = |link: &str| format!("{} ![shot]({link}) {}", PLAN[0], PLAN[1]);
        h.signals.send(delta("m:0", &with("/tmp/a.png"))).await.unwrap();
        let stored = with("cctui-img://0123456789abcdef0123456789abcdef0123456789abcdef");
        h.signals.send(Signal::Text(stored.as_str().into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        let spoken = Mock::log(&h.mock.synthesized).join(" ");
        assert_eq!(spoken.matches(PLAN[0]).count(), 1, "{spoken}");
        assert_eq!(spoken.matches(PLAN[1]).count(), 1, "{spoken}");
    }

    /// One reply of each kind of markdown, streamed in small pieces with a
    /// pause before its stored form, whose picture link is another one.
    #[tokio::test(start_paused = true)]
    async fn a_reply_of_any_shape_is_read_once_with_tool_calls_in_between() {
        let parts = [
            "**The kettle is on.** I looked at it *twice* to be sure of that.",
            "Three things are left:\n\n- **Cups:** two of them, on the shelf.\n- `sugar` in the jar.\n- Milk, if there is any.",
            "| Tea | Minutes |\n|---|---|\n| Green | 2 |\n\nThe table above says it all, I think.",
            "Read [the long guide](https://example.org/a_b/c?d=e) when you find the time.",
            "Run this:\n\n```sh\nmake tea. now\n```\n\nThen wait for it to be done.",
            "Here it is.\n\n![Tea: before, and after](/tmp/tea.png)",
            "![one](/tmp/1.png)\n\nAnd this one shows it from the other side.\n\n![two](/tmp/2.png)",
        ];
        let mut h = start(Mock::default(), Prefs::default()).await;
        for (i, part) in parts.iter().enumerate() {
            let chars: Vec<char> = part.chars().collect();
            for piece in chars.chunks(7) {
                let piece: String = piece.iter().collect();
                h.signals.send(delta(&format!("m:{i}"), &piece)).await.unwrap();
            }
            tokio::time::sleep(PAUSE_FLUSH * 2).await;
            let stored = part.replace("(/tmp/", "(cctui-img://0123456789abcdef0123456789abcdef-");
            h.signals.send(Signal::Text(stored.as_str().into())).await.unwrap();
        }
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        let once: Vec<String> = parts
            .iter()
            .map(|p| super::super::text::strip_markdown(p).replace('\n', " "))
            .collect();
        assert_eq!(Mock::log(&h.mock.synthesized).join(" "), once.join(" "));
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_tried_again_does_not_read_the_reply_again() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.signals.send(delta("m:0", &format!("{} Then we", PLAN[0]))).await.unwrap();
        h.signals.send(delta("m:1", &PLAN.join(" "))).await.unwrap();
        let spoken = plan_block(&mut h).await;
        let count = |line: &str| spoken.iter().filter(|s| s.contains(line)).count();
        assert_eq!((count(PLAN[1]), count(PLAN[2])), (1, 1), "{spoken:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_connection_reads_only_the_rest_of_the_reply() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let resume = VoiceClientMsg::Resume {
            conversation: "c".into(),
            utterances: 0,
            again: true,
            heard: PLAN[..2].join("\n"),
            ticket: None,
            device: None,
            silent: false,
            plays: false,
        };
        h.inbound.send(Inbound::Control(resume)).await.unwrap();
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Resumed { .. }))).await;
        assert_eq!(plan_block(&mut h).await, vec![PLAN[2]]);
        h.signals.send(Signal::TurnStart("again".into())).await.unwrap();
        assert_eq!(plan_block(&mut h).await.len(), 4, "a later reply is read in full");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pause_inside_a_word_holds_it_until_the_word_ends() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.signals.send(delta("m:0", "Bl")).await.unwrap();
        tokio::time::sleep(PAUSE_FLUSH * 2).await;
        assert!(Mock::log(&h.mock.synthesized).is_empty(), "nothing spoken mid-word");
        h.signals.send(delta("m:0", "ue.")).await.unwrap();
        tokio::time::sleep(PAUSE_FLUSH * 2).await;
        h.signals.send(Signal::Text("Blue.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Blue."]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_block_ahead_of_its_last_delta_is_spoken_once() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        stream_short(&h, " explicitly ask me").await;
        h.signals.send(Signal::Text(SHORT.into())).await.unwrap();
        h.signals.send(delta("m:0", " to post.")).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), SHORT_SPOKEN);
    }

    #[test]
    fn a_delta_repeating_spoken_block_text_is_skipped_until_it_departs() {
        let mut ahead = "ask me to post. Then more".to_owned();
        assert_eq!(spoken_ahead(&mut ahead, " ask me to"), " ask me to".len());
        assert_eq!(ahead, " post. Then more");
        assert_eq!(spoken_ahead(&mut ahead, " post. Than"), " post. Th".len());
        assert!(ahead.is_empty());
        assert_eq!(spoken_ahead(&mut ahead, "anything"), 0);
    }

    #[test]
    fn a_block_a_few_characters_off_its_stream_is_not_spoken_again() {
        let streamed = "It’s a long opening sentence that keeps going. And";
        let block = "It's a long opening sentence that keeps going. And the end.";
        assert_eq!(reconcile(streamed, block), (String::new(), "the end.".to_owned()));
        let whole = "It's a long opening sentence that keeps going. And";
        assert_eq!(reconcile(streamed, whole), (String::new(), String::new()));
        let other = "Something else entirely was written in this block.";
        assert_eq!(reconcile(streamed, other), (streamed.to_owned(), format!("\n{other}")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_stream_speaks_its_finished_sentences_after_a_pause() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let t0 = Instant::now();
        h.signals.send(delta("m:0", "Sure. Let me")).await.unwrap();
        tokio::time::sleep(PAUSE_FLUSH.checked_sub(Duration::from_millis(100)).unwrap()).await;
        assert!(h.out.try_recv().is_err(), "nothing spoken before the pause");
        h.collect_until(is_speak_start).await;
        assert!(t0.elapsed() >= PAUSE_FLUSH, "{:?}", t0.elapsed());
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Sure."))).await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Sure."]);
        h.signals.send(Signal::TurnEnd).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Let me"))).await;
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Sure.", "Let me"]);
    }

    const REPLY: &str = "The sky looks blue because air scatters short waves. Sunlight holds \
        every colour, but blue light bounces off gas molecules the most. That scattered blue \
        reaches your eyes from every direction. At sunset the light crosses more air, so the \
        blue is scattered away. What is left is the red and orange you see.";

    /// Time to the first `speak_start` and to the end of the reply, for a reply
    /// arriving 8 characters every 20 ms, streamed as deltas or as one block.
    async fn first_audio(stream: bool) -> (Duration, Duration) {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let signals = h.signals.clone();
        let t0 = Instant::now();
        let feeder = tokio::spawn(async move {
            for chunk in REPLY.as_bytes().chunks(8) {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if stream {
                    let text = std::str::from_utf8(chunk).unwrap();
                    signals.send(delta("m:0", text)).await.unwrap();
                }
            }
            let done = t0.elapsed();
            signals.send(Signal::Text(REPLY.into())).await.unwrap();
            signals.send(Signal::TurnEnd).await.unwrap();
            done
        });
        h.collect_until(is_speak_start).await;
        let first = t0.elapsed();
        let done = feeder.await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        let spoken = Mock::log(&h.mock.synthesized).concat().replace(' ', "");
        assert_eq!(spoken, REPLY.replace(' ', ""));
        (first, done)
    }

    #[tokio::test(start_paused = true)]
    async fn a_streamed_reply_reaches_first_audio_at_its_first_sentence_not_its_end() {
        let (streamed, done) = first_audio(true).await;
        let (block, _) = first_audio(false).await;
        eprintln!("first audio: streamed {streamed:?}, block {block:?}, reply done {done:?}");
        assert_eq!(streamed, Duration::from_millis(140), "the chunk after the first 52 chars");
        assert!(block >= done, "{block:?} < {done:?}");
        assert!(streamed * 5 < done, "{streamed:?} vs {done:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_synthesis_is_retried_once_before_its_sentence_is_skipped() {
        let mock = Mock { synth_failures: Mutex::new(1), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        let is_error = |f: &Outbound| matches!(f, Outbound::Control(VoiceServerMsg::Error { .. }));
        h.signals.send(Signal::Text("Kept.".into())).await.unwrap();
        let frames = h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert!(!frames.iter().any(is_error), "{frames:?}");
        assert!(frames.contains(&Outbound::Audio(Bytes::from_static(b"Kept."))), "{frames:?}");
        *h.mock.synth_failures.lock().unwrap() = 2;
        h.signals.send(Signal::Text("Lost. Next.".into())).await.unwrap();
        let frames = h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(frames.iter().filter(|&f| is_error(f)).count(), 1, "{frames:?}");
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Kept.", "Next."]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_block_longer_than_both_queues_is_spoken_to_the_end() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let block = (1..=200).map(|i| format!("Line {i}.")).collect::<Vec<_>>().join(" ");
        h.signals.send(Signal::Text(block.as_str().into())).await.unwrap();
        h.collect_until(|f| {
            matches!(f, Outbound::Control(VoiceServerMsg::SpeakEnd { line_id }) if line_id == "1-200")
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn barge_in_cancels_synthesis_and_interrupts_a_running_turn() {
        let mock = Mock { transcript: Mutex::new("go".into()), stall: true, ..Mock::default() };
        let mut h = start(mock, Prefs { barge_in: true, ..Prefs::default() }).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Transcript { .. })))
            .await;
        h.signals.send(Signal::Text("Alpha. Beta.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Alpha."))).await;

        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        let frames = h.quiet().await;
        assert!(frames.contains(&state(VoiceState::Thinking)), "{frames:?}");
        assert!(!frames.iter().any(|f| matches!(f, Outbound::Audio(_))), "{frames:?}");
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Alpha."], "Beta was never synthesized");
        assert_eq!(Mock::log(&h.mock.interrupts), 1);

        h.signals.send(Signal::Text("Leftover of the cut turn.".into())).await.unwrap();
        h.signals.send(Signal::TurnEnd).await.unwrap();
        let frames = h.quiet().await;
        assert_eq!(frames, vec![state(VoiceState::Listening)]);
        assert_eq!(Mock::log(&h.mock.synthesized), vec!["Alpha."]);
    }

    #[tokio::test(start_paused = true)]
    async fn barge_in_without_the_pref_only_stops_playback() {
        let mock = Mock { transcript: Mutex::new("go".into()), stall: true, ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Transcript { .. })))
            .await;
        h.signals.send(Signal::Text("Alpha.".into())).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Alpha."))).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.interrupts), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn mode_updates_apply_to_later_sentences() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        h.inbound
            .send(Inbound::Control(VoiceClientMsg::Mode {
                barge_in: None,
                spoken_style: Some(SpokenStyle::Verbose),
                voice: Some("bf_emma".into()),
                language: None,
                commands: None,
                stop_words: None,
            }))
            .await
            .unwrap();
        h.mock.transcript.lock().unwrap().push_str("hello");
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Transcript { .. })))
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(Mock::log(&h.mock.sent)[0].contains("as much detail as needed"));
    }

    fn is_error(f: &Outbound) -> bool {
        matches!(f, Outbound::Control(VoiceServerMsg::Error { .. }))
    }

    fn transcripts(frames: &[Outbound]) -> Vec<String> {
        frames
            .iter()
            .filter_map(|f| match f {
                Outbound::Control(VoiceServerMsg::Transcript { text }) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    /// Five minutes of a continuous tone: nothing in it reads as silence.
    fn five_minutes() -> Bytes {
        Bytes::from([0x00u8, 0x40].repeat(5 * 60 * 16_000))
    }

    fn ten_chunks() -> String {
        (1..=10).map(|n| format!("p{n}")).collect::<Vec<_>>().join(" ")
    }

    /// Frames until the whole transcript is in, then the settled tail.
    async fn heard_whole(h: &mut Harness, whole: &str) -> Vec<Outbound> {
        let mut frames = h
            .collect_until(|f| {
                matches!(f, Outbound::Control(VoiceServerMsg::Transcript { text }) if text == whole)
            })
            .await;
        frames.extend(h.quiet().await);
        frames
    }

    #[tokio::test(start_paused = true)]
    async fn a_five_minute_utterance_sent_whole_is_heard_in_chunks_and_sent_once() {
        let mock = Mock { numbered: true, ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(five_minutes())).await.unwrap();
        let frames = heard_whole(&mut h, &ten_chunks()).await;
        assert!(!frames.iter().any(is_error), "{frames:?}");
        assert_eq!(transcripts(&frames).len(), 10);
        assert_eq!(transcripts(&frames)[1], "p1 p2");
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].ends_with(&ten_chunks()), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_five_minute_utterance_streamed_in_parts_is_sent_once_in_order() {
        let mock = Mock { numbered: true, ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        let whole = five_minutes();
        let part = whole.len() / 10;
        for i in 0..9 {
            h.inbound.send(Inbound::Part(whole.slice(i * part..(i + 1) * part))).await.unwrap();
        }
        h.inbound.send(Inbound::Audio(whole.slice(9 * part..))).await.unwrap();
        let frames = heard_whole(&mut h, &ten_chunks()).await;
        assert!(!frames.iter().any(is_error), "{frames:?}");
        assert_eq!(frames.iter().filter(|f| **f == state(VoiceState::Thinking)).count(), 1);
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].ends_with(&ten_chunks()), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn streamed_parts_are_transcribed_as_they_arrive_and_joined() {
        let mock = Mock { echo: true, ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.collect_until(is_transcript).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(Inbound::Part(Bytes::from_static(b"two"))).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"three"))).await.unwrap();
        let frames = heard_whole(&mut h, "one two three").await;
        assert_eq!(transcripts(&frames), vec!["one two", "one two three"]);
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].ends_with("one two three"), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_streamed_utterance_may_end_without_a_last_part() {
        let mock = Mock { echo: true, ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::UtteranceEnd).await.unwrap();
        let frames = heard_whole(&mut h, "one").await;
        assert!(!frames.iter().any(is_error), "{frames:?}");
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].ends_with("one"), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_chunk_is_retried_before_the_utterance_goes_on() {
        let mock = Mock { echo: true, stt_failures: Mutex::new(1), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"two"))).await.unwrap();
        let frames = heard_whole(&mut h, "one two").await;
        assert!(!frames.iter().any(is_error), "{frames:?}");
        assert!(Mock::log(&h.mock.sent)[0].ends_with("one two"));
    }

    #[tokio::test(start_paused = true)]
    async fn an_utterance_the_page_gave_up_counts_as_one() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, Prefs::default()).await;
        h.inbound.send(Inbound::UtteranceEnd).await.unwrap();
        let frames = h.collect_until(is_delivered).await;
        let none = VoiceServerMsg::Delivered { utterances: 1, sent: false, quiet: false };
        assert_eq!(frames.last(), Some(&Outbound::Control(none)));
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        let frames = h.collect_until(is_delivered).await;
        let one = VoiceServerMsg::Delivered { utterances: 2, sent: true, quiet: false };
        assert_eq!(frames.last(), Some(&Outbound::Control(one)));
    }

    #[tokio::test(start_paused = true)]
    async fn speech_is_heard_although_the_service_is_away_for_two_seconds() {
        let mock = Mock { echo: true, stt_failures: Mutex::new(2), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(Mock::log(&h.mock.sent).is_empty(), "it is asked again only now");
        h.collect_until(is_delivered).await;
        assert!(Mock::log(&h.mock.sent)[0].ends_with("one"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_chunk_that_keeps_failing_is_reported_and_the_rest_is_still_sent() {
        let mock = Mock { echo: true, stt_failures: Mutex::new(3), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::Part(Bytes::from_static(b"two"))).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"three"))).await.unwrap();
        tokio::time::sleep(Duration::from_secs(4)).await;
        let frames = heard_whole(&mut h, "[inaudible] two three").await;
        assert_eq!(frames.iter().filter(|f| is_error(f)).count(), 1, "{frames:?}");
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].ends_with("[inaudible] two three"), "{sent:?}");
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), [PART_MISSED]);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_sent_of_an_utterance_that_was_not_heard_at_all() {
        let mock = Mock { echo: true, stt_failures: Mutex::new(6), ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"two"))).await.unwrap();
        tokio::time::sleep(Duration::from_secs(7)).await;
        let frames = h.collect_until(is_delivered).await;
        let none = VoiceServerMsg::Delivered { utterances: 1, sent: false, quiet: false };
        assert_eq!(frames.last(), Some(&Outbound::Control(none)));
        assert!(Mock::log(&h.mock.sent).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn the_model_warms_on_open_and_an_early_utterance_waits_for_it() {
        let gate = Arc::new(Semaphore::new(0));
        let mock = Mock {
            transcript: Mutex::new("hello".into()),
            warm_gate: Some(gate.clone()),
            ..Mock::default()
        };
        let mut h = start_cold(mock, Prefs::default());
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        let frames = h.quiet().await;
        assert_eq!(frames, vec![state(VoiceState::Warming)]);
        assert_eq!(Mock::log(&h.mock.stt_calls), vec!["warm -"]);
        gate.add_permits(1);
        let frames = h.collect_until(is_transcript).await;
        assert_eq!(
            frames,
            vec![
                state(VoiceState::Thinking),
                Outbound::Control(VoiceServerMsg::Transcript { text: "hello".into() }),
            ]
        );
        assert_eq!(Mock::log(&h.mock.stt_calls), vec!["warm -", "hear -"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_model_is_kept_warm_every_keepalive() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let step = |d: Duration| async move {
            tokio::time::sleep(d).await;
            tokio::task::yield_now().await;
        };
        step(STT_KEEPALIVE.checked_sub(Duration::from_secs(1)).unwrap()).await;
        assert_eq!(h.mock.warms(), 1);
        step(Duration::from_secs(2)).await;
        assert_eq!(h.mock.warms(), 2);
        step(STT_KEEPALIVE).await;
        assert_eq!(h.mock.warms(), 3);

        step(Duration::from_secs(30)).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.quiet().await;
        step(STT_KEEPALIVE.checked_sub(Duration::from_secs(5)).unwrap()).await;
        assert_eq!(h.mock.warms(), 3, "an utterance counts as use");
        step(Duration::from_secs(10)).await;
        assert_eq!(h.mock.warms(), 4);
        assert!(!h.quiet().await.contains(&state(VoiceState::Warming)), "keepalives stay silent");
    }

    #[tokio::test(start_paused = true)]
    async fn a_language_pick_rewarms_and_routes_later_utterances() {
        let mut h = start(Mock::default(), Prefs::default()).await;
        let pick = |language: &str| {
            Inbound::Control(VoiceClientMsg::Mode {
                barge_in: None,
                spoken_style: None,
                voice: None,
                language: Some(language.into()),
                commands: None,
                stop_words: None,
            })
        };
        h.inbound.send(pick("FR")).await.unwrap();
        let frames = h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert_eq!(frames, vec![state(VoiceState::Warming), state(VoiceState::Listening)]);
        h.inbound.send(pick("fr")).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.quiet().await;
        h.inbound.send(pick("auto")).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(&[0, 0]))).await.unwrap();
        h.quiet().await;
        assert_eq!(
            Mock::log(&h.mock.stt_calls),
            vec!["warm -", "warm fr", "hear fr", "warm -", "hear -"]
        );
    }

    fn listen(part_ms: Option<u32>) -> Outbound {
        Outbound::Control(VoiceServerMsg::Listen { part_ms, min_part_ms: None })
    }

    fn transcript_is(text: &'static str) -> impl Fn(&Outbound) -> bool {
        move |f| matches!(f, Outbound::Control(VoiceServerMsg::Transcript { text: t }) if t == text)
    }

    /// A loop past its opening warm-up, asking the browser for small parts.
    async fn start_live(mock: Mock) -> Harness {
        let mut h = start_cold(mock, Prefs::default());
        let frames = h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        assert!(frames.contains(&listen(Some(STREAM_PART_MS))), "{frames:?}");
        h
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_utterance_relays_partials_as_parts_arrive_and_is_sent_once() {
        let mut h = start_live(Mock::live()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        let mut frames = h.collect_until(transcript_is("one")).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"two"))).await.unwrap();
        frames.extend(h.collect_until(transcript_is("one two")).await);
        assert!(!frames.contains(&state(VoiceState::Thinking)), "still listening: {frames:?}");
        assert!(Mock::log(&h.mock.sent).is_empty());
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"three"))).await.unwrap();
        let frames = heard_whole(&mut h, "one two three").await;
        assert_eq!(frames[0], state(VoiceState::Thinking));
        assert_eq!(transcripts(&frames), vec!["one two three"], "the final repeats no partial");
        assert!(!frames.iter().any(is_error), "{frames:?}");
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].ends_with("\n\none two three"), "{sent:?}");
        assert_eq!(h.mock.calls("hear"), 0, "nothing heard in batch");
        assert_eq!(h.mock.calls("stream"), 1);
        assert_eq!(h.mock.streams_closed.load(Ordering::SeqCst), 1, "closed after its final");
    }

    #[tokio::test(start_paused = true)]
    async fn live_utterances_each_get_a_stream_and_are_sent_in_order() {
        let mut h = start_live(Mock::live()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"first"))).await.unwrap();
        h.inbound.send(Inbound::UtteranceEnd).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"second"))).await.unwrap();
        heard_whole(&mut h, "second").await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].ends_with("first") && sent[1].ends_with("second"), "{sent:?}");
        assert_eq!(h.mock.calls("stream"), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_stream_failing_mid_utterance_falls_back_to_batch_for_that_utterance() {
        let mock = Mock { stream_closes: Mutex::new(vec![1013]), ..Mock::live() };
        let mut h = start_live(mock).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::Part(Bytes::from_static(b"two"))).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"three"))).await.unwrap();
        let frames = heard_whole(&mut h, "onetwothree").await;
        assert!(!frames.iter().any(is_error), "{frames:?}");
        assert!(!frames.contains(&listen(None)), "a busy model is tried again: {frames:?}");
        assert_eq!(h.mock.calls("hear"), 1);
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"four"))).await.unwrap();
        heard_whole(&mut h, "four").await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].ends_with("onetwothree") && sent[1].ends_with("four"), "{sent:?}");
        assert_eq!(h.mock.calls("stream"), 2);
        assert_eq!(h.mock.calls("hear"), 1, "the second utterance was heard live");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_will_not_open_leaves_the_utterance_to_batch() {
        let mock = Mock { stream_open_failures: Mutex::new(1), ..Mock::live() };
        let mut h = start_live(mock).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"two"))).await.unwrap();
        let frames = heard_whole(&mut h, "onetwo").await;
        assert!(!frames.iter().any(is_error), "{frames:?}");
        assert_eq!(Mock::log(&h.mock.sent).len(), 1);
        assert_eq!(h.mock.calls("stream"), 1, "opened once per utterance");
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_stream_asks_for_big_parts_until_the_language_changes() {
        let mock = Mock { stream_closes: Mutex::new(vec![1008]), ..Mock::live() };
        let mut h = start_live(mock).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        let frames = heard_whole(&mut h, "one").await;
        assert!(frames.contains(&listen(None)), "{frames:?}");
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"two"))).await.unwrap();
        heard_whole(&mut h, "two").await;
        assert_eq!(h.mock.calls("stream"), 1, "a refusal is not retried");
        assert_eq!(Mock::log(&h.mock.sent).len(), 2);
        let pick = VoiceClientMsg::Mode {
            barge_in: None,
            spoken_style: None,
            voice: None,
            language: Some("en".into()),
            commands: None,
            stop_words: None,
        };
        h.inbound.send(Inbound::Control(pick)).await.unwrap();
        h.collect_until(|f| *f == listen(Some(STREAM_PART_MS))).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"three"))).await.unwrap();
        heard_whole(&mut h, "three").await;
        assert_eq!(h.mock.calls("stream"), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_live_utterance_whose_final_comes_back_empty_sends_what_was_heard() {
        let mut h = start_live(Mock { empty_finals: true, ..Mock::live() }).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.inbound.send(Inbound::Part(Bytes::from_static(b"two"))).await.unwrap();
        h.collect_until(transcript_is("one two")).await;
        h.inbound.send(Inbound::UtteranceEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        h.quiet().await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].ends_with("\n\none two"), "{sent:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn finals_the_service_sends_before_the_utterance_end_are_all_sent() {
        let mut h = start_live(Mock { final_each_part: true, ..Mock::live() }).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.collect_until(transcript_is("one")).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"two"))).await.unwrap();
        h.collect_until(transcript_is("one two")).await;
        h.inbound.send(Inbound::UtteranceEnd).await.unwrap();
        h.collect_until(|f| *f == state(VoiceState::Thinking)).await;
        h.quiet().await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].ends_with("\n\none two"), "{sent:?}");
        assert_eq!(h.mock.calls("hear"), 0, "nothing heard in batch");
    }

    #[tokio::test(start_paused = true)]
    async fn a_speech_to_text_that_fails_to_warm_is_reported_at_once() {
        let mut h = start_cold(Mock { warm_fails: true, ..Mock::default() }, Prefs::default());
        let frames = h.collect_until(is_error).await;
        assert_eq!(
            frames.last(),
            Some(&Outbound::Control(VoiceServerMsg::Error {
                message: "speech-to-text unavailable: transcription failed: 500".into()
            }))
        );
        h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        tokio::time::sleep(STT_KEEPALIVE * 2).await;
        assert!(!h.quiet().await.iter().any(is_error), "keepalives fail quietly");
    }

    #[tokio::test(start_paused = true)]
    async fn closing_the_socket_discards_a_live_utterance() {
        let mut h = start_live(Mock::live()).await;
        h.inbound.send(Inbound::Part(Bytes::from_static(b"one"))).await.unwrap();
        h.collect_until(transcript_is("one")).await;
        let Harness { mock, inbound, _task: task, .. } = h;
        drop(inbound);
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while mock.streams_closed.load(Ordering::SeqCst) == 0 {
            assert!(tokio::time::Instant::now() < deadline, "stream still open");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(Mock::log(&mock.sent).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_model_never_asks_the_browser_for_small_parts() {
        let mut h = start(Mock { echo: true, ..Mock::default() }, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        let frames = heard_whole(&mut h, "one").await;
        assert!(
            !frames.iter().any(|f| matches!(f, Outbound::Control(VoiceServerMsg::Listen { .. })))
        );
        assert_eq!(h.mock.calls("stream"), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_batch_model_asks_the_browser_for_the_instance_part_length() {
        let mock = Mock { echo: true, min_part_ms: Some(2_000), ..Mock::default() };
        let mut h = start_cold(mock, Prefs::default());
        let frames = h.collect_until(|f| *f == state(VoiceState::Listening)).await;
        let part =
            Outbound::Control(VoiceServerMsg::Listen { part_ms: None, min_part_ms: Some(2_000) });
        assert_eq!(frames.iter().filter(|f| **f == part).count(), 1, "{frames:?}");
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        let frames = heard_whole(&mut h, "one").await;
        assert!(!frames.contains(&part), "told once: {frames:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_stream_keeps_the_instance_part_length() {
        let mock = Mock {
            stream_closes: Mutex::new(vec![1008]),
            min_part_ms: Some(2_000),
            ..Mock::live()
        };
        let mut h = start_cold(mock, Prefs::default());
        let live = Outbound::Control(VoiceServerMsg::Listen {
            part_ms: Some(STREAM_PART_MS),
            min_part_ms: Some(2_000),
        });
        h.collect_until(|f| *f == live).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"one"))).await.unwrap();
        let frames = heard_whole(&mut h, "one").await;
        let batch =
            Outbound::Control(VoiceServerMsg::Listen { part_ms: None, min_part_ms: Some(2_000) });
        assert!(frames.contains(&batch), "{frames:?}");
    }

    async fn at_a_desk() -> Harness {
        at_a_desk_with(Prefs::default()).await
    }

    async fn at_a_desk_with(prefs: Prefs) -> Harness {
        let named =
            |id: &str, name: &str| Named { id: id.into(), name: name.into(), helper: false };
        let roster = vec![named("a", "Android app"), named("b", "Backlog"), named("i", "Garden")];
        let voices = vec!["af_bella".to_owned(), "am_onyx".to_owned()];
        let mut desk = Desk::new(roster[0].clone(), voices);
        desk.set_roster(roster);
        let desk = Some(Arc::new(Mutex::new(desk)));
        start(Mock { echo: true, desk, ..Mock::default() }, prefs).await
    }

    fn of(session: &str, signal: Signal) -> Signal {
        Signal::Of { session: session.into(), signal: Box::new(signal) }
    }

    async fn hear(h: &mut Harness, text: &'static str) -> Vec<Outbound> {
        h.inbound.send(Inbound::Audio(Bytes::from_static(text.as_bytes()))).await.unwrap();
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Delivered { .. }))).await
    }

    async fn attach(h: &Harness, id: &str, session: &str, files: Option<&[&str]>) {
        let files = files.map(|f| f.iter().map(|&f| f.to_owned()).collect());
        let msg = VoiceClientMsg::Attach { id: id.into(), session_id: session.into(), files };
        h.inbound.send(Inbound::Control(msg)).await.unwrap();
    }

    fn attached(id: &str) -> Outbound {
        Outbound::Control(VoiceServerMsg::Attached { id: id.into() })
    }

    #[tokio::test]
    async fn attached_files_go_with_the_next_message_to_their_session_only() {
        let mut h = at_a_desk().await;
        attach(&h, "1", "b", Some(&["/up/b/shot.png"])).await;
        let frames = hear(&mut h, "Is it done?").await;
        assert!(!frames.contains(&attached("1")), "they are for another session: {frames:?}");
        let frames = hear(&mut h, "Ask backlog what this is.").await;
        assert!(frames.contains(&attached("1")), "{frames:?}");
        hear(&mut h, "And this?").await;
        h.quiet().await;
        let sent = Mock::log(&h.mock.sent);
        assert!(sent[0].ends_with("\n\nIs it done?"), "{}", sent[0]);
        assert!(
            sent[1].ends_with("\n\n[shot.png]\nwhat this is.\n\nAttached file:\n- /up/b/shot.png"),
            "{}",
            sent[1]
        );
        assert!(sent[2].ends_with("\n\nAnd this?"), "once only: {}", sent[2]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_waits_for_the_upload_of_its_files() {
        let mut h = at_a_desk().await;
        attach(&h, "1", "a", None).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Look at this."))).await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        attach(&h, "1", "a", Some(&["/up/a/notes.txt"])).await;
        h.collect_until(|f| *f == attached("1")).await;
        let sent = Mock::log(&h.mock.sent);
        assert!(
            sent[0].ends_with("Look at this.\n\nAttached file:\n- /up/a/notes.txt"),
            "{}",
            sent[0]
        );
    }

    #[tokio::test]
    async fn a_named_session_gets_the_message_and_answers_in_its_own_voice() {
        let mut h = at_a_desk().await;
        hear(&mut h, "Is it done?").await;
        let frames = hear(&mut h, "Ask backlog what is left.").await;
        let moved = VoiceServerMsg::Session {
            session_id: "b".into(),
            name: "Backlog".into(),
            follows: false,
        };
        assert!(frames.contains(&Outbound::Control(moved)), "{frames:?}");
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.sent_to), [Some("a".to_owned()), Some("b".to_owned())]);
        assert!(Mock::log(&h.mock.sent)[1].ends_with("\n\nwhat is left."));
        h.signals.send(of("b", Signal::Text("Two tickets.".into()))).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), ["Backlog.", "Two tickets."]);
        let voices = Mock::log(&h.mock.voices);
        assert!(voices[0].is_some() && voices[0] == voices[1], "{voices:?}");
    }

    #[tokio::test]
    async fn another_sessions_answer_waits_until_it_is_asked_for() {
        let mut h = at_a_desk().await;
        hear(&mut h, "Is it done?").await;
        hear(&mut h, "Switch to backlog.").await;
        h.quiet().await;
        h.signals.send(of("i", Signal::Text("Not in this conversation.".into()))).await.unwrap();
        h.signals.send(of("i", Signal::TurnEnd)).await.unwrap();
        h.signals.send(of("a", Signal::Text("It is done.".into()))).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), ["Backlog."]);
        h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        hear(&mut h, "Next.").await;
        h.quiet().await;
        assert_eq!(
            Mock::log(&h.mock.synthesized),
            [
                "Backlog.",
                "Android app has an answer.",
                "Say next to hear it.",
                "Android app.",
                "It is done."
            ]
        );
        assert_eq!(Mock::log(&h.mock.sent_to).len(), 1);
    }

    #[tokio::test]
    async fn only_a_message_that_was_sent_counts_as_one() {
        let mut h = at_a_desk().await;
        let done = |quiet| VoiceServerMsg::Delivered { utterances: 1, sent: true, quiet };
        let end = |frames: Vec<Outbound>| match frames.last() {
            Some(Outbound::Control(VoiceServerMsg::Delivered { sent, quiet, .. })) => {
                VoiceServerMsg::Delivered { utterances: 1, sent: *sent, quiet: *quiet }
            }
            other => panic!("{other:?}"),
        };
        for text in ["Switch to backlog.", "Who am I talking to?", "Go back."] {
            assert_eq!(end(hear(&mut h, text).await), done(true), "{text}");
        }
        let asked = VoiceServerMsg::Delivered { utterances: 1, sent: false, quiet: false };
        assert_eq!(end(hear(&mut h, "Ask banana if it is done.").await), asked);
        assert_eq!(end(hear(&mut h, "Switch to backlog.").await), done(true));
        h.quiet().await;
        let said = Mock::log(&h.mock.synthesized);
        assert!(said.iter().any(|l| l.contains("was not sent.")), "{said:?}");
        assert_eq!(end(hear(&mut h, "Is it done?").await), done(false));
        assert_eq!(ids(&h), ["b"]);
    }

    #[tokio::test]
    async fn a_yes_answers_the_question_that_was_heard_last() {
        for (says, own) in [("Done. Shall I push it?", true), ("See example.com/a?b now.", false)] {
            let mut h = at_a_desk().await;
            hear(&mut h, "Ask banana if it is done.").await;
            h.quiet().await;
            h.signals.send(of("a", Signal::Text(says.into()))).await.unwrap();
            h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
            h.quiet().await;
            hear(&mut h, "Yes.").await;
            h.quiet().await;
            assert_eq!(ids(&h), ["a"], "{says}");
            let sent = Mock::log(&h.mock.sent);
            assert!(sent[0].ends_with(if own { "Yes." } else { "if it is done." }), "{sent:?}");
            let said = Mock::log(&h.mock.synthesized);
            assert_eq!(said.last().is_some_and(|l| l.contains("was not sent.")), own, "{said:?}");
        }
        let mut h = at_a_desk().await;
        h.signals.send(of("a", Signal::Text("Shall I push it?".into()))).await.unwrap();
        h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        hear(&mut h, "Ask banana if it is done.").await;
        h.quiet().await;
        hear(&mut h, "Yes.").await;
        assert!(Mock::log(&h.mock.sent)[0].ends_with("if it is done."), "asked before ours");
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Asked {
        BeforeTheYes,
        WhileItWaits,
        InANoise,
        Never,
    }

    #[tokio::test(start_paused = true)]
    async fn a_yes_never_answers_a_question_not_heard_yet() {
        use Asked::{BeforeTheYes, InANoise, Never, WhileItWaits};
        for (plays, when, own) in [
            (true, BeforeTheYes, true),
            (true, WhileItWaits, false),
            (true, InANoise, true),
            (true, Never, false),
            (false, BeforeTheYes, true),
            (false, WhileItWaits, false),
            (false, InANoise, true),
        ] {
            let why = format!("plays {plays}, heard {when:?}");
            let mut h = at_a_desk_with(merging()).await;
            let hello = VoiceClientMsg::Resume {
                conversation: "c".into(),
                utterances: 0,
                again: false,
                heard: String::new(),
                ticket: None,
                device: None,
                silent: false,
                plays,
            };
            h.inbound.send(Inbound::Control(hello)).await.unwrap();
            hear(&mut h, "Ask banana if it is done.").await;
            h.quiet().await;
            if when == InANoise {
                let start = VoiceClientMsg::SpeechStart { to: None };
                h.inbound.send(Inbound::Control(start)).await.unwrap();
            }
            if when == WhileItWaits {
                h.inbound.send(Inbound::Audio(Bytes::from_static(b"Yes."))).await.unwrap();
                h.collect_until(transcript_is("Yes.")).await;
            }
            h.signals.send(of("a", Signal::Text("Shall I push it?".into()))).await.unwrap();
            h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
            let frames = h.quiet().await;
            let id = frames.iter().find_map(|f| match f {
                Outbound::Control(VoiceServerMsg::SpeakStart { line_id, text, .. })
                    if text == "Shall I push it?" =>
                {
                    Some(line_id.clone())
                }
                _ => None,
            });
            if plays && when != Never {
                let played = VoiceClientMsg::Played { line_id: id.expect(&why) };
                h.inbound.send(Inbound::Control(played)).await.unwrap();
            }
            if when == InANoise {
                h.inbound.send(Inbound::Control(VoiceClientMsg::SpeechDrop {})).await.unwrap();
            }
            h.quiet().await;
            if when != WhileItWaits {
                h.inbound.send(Inbound::Audio(Bytes::from_static(b"Yes."))).await.unwrap();
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            h.quiet().await;
            let sent = Mock::log(&h.mock.sent);
            let want = if own { "Yes." } else { "if it is done." };
            assert!(sent.len() == 1 && sent[0].ends_with(want), "{why}: {sent:?}");
        }
    }

    #[tokio::test]
    async fn an_unknown_name_sends_nothing_and_says_so() {
        let mut h = at_a_desk().await;
        let frames = hear(&mut h, "Switch to banana.").await;
        let unsent = VoiceServerMsg::Delivered { utterances: 1, sent: false, quiet: false };
        assert_eq!(frames.last(), Some(&Outbound::Control(unsent)));
        h.quiet().await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        assert!(Mock::log(&h.mock.synthesized)[0].contains("banana"));
    }

    #[tokio::test]
    async fn a_message_for_the_wrong_session_is_corrected_there_and_sent_on() {
        let mut h = at_a_desk().await;
        hear(&mut h, "Did the backup run?").await;
        hear(&mut h, "No, I meant Garden.").await;
        let ids = Mock::log(&h.mock.sent_to).into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(ids, ["a", "a", "i"]);
        let sent = Mock::log(&h.mock.sent);
        assert!(sent[1].starts_with("Ignore my previous message"));
        assert!(sent[2].ends_with("Did the backup run?"));
    }

    #[tokio::test]
    async fn the_result_of_a_job_is_announced_although_a_message_was_taken_back() {
        let mut h = at_a_desk().await;
        h.signals.send(Signal::TurnStart("Build the release.".into())).await.unwrap();
        hear(&mut h, "Did the backup run?").await;
        hear(&mut h, "No, I meant Garden.").await;
        let word = Mock::log(&h.mock.sent)[1].clone();
        h.signals.send(of("a", Signal::Text("The release is built.".into()))).await.unwrap();
        h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        let said = Mock::log(&h.mock.synthesized);
        assert!(said.iter().any(|line| line.contains("has an answer")), "{said:?}");
        h.signals.send(of("a", Signal::TurnStart(word))).await.unwrap();
        h.signals.send(of("a", Signal::Text("Okay, ignoring it.".into()))).await.unwrap();
        h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        hear(&mut h, "Next.").await;
        h.quiet().await;
        let said = Mock::log(&h.mock.synthesized);
        assert!(said.iter().any(|line| line == "The release is built."), "{said:?}");
        assert!(!said.iter().any(|line| line.contains("ignoring")), "{said:?}");
    }

    #[tokio::test]
    async fn a_message_that_would_close_a_question_is_sent_only_after_a_yes() {
        let mut h = at_a_desk().await;
        *h.mock.open.lock().unwrap() = Some(false);
        let frames = hear(&mut h, "Is it done?").await;
        let unsent = VoiceServerMsg::Delivered { utterances: 1, sent: false, quiet: false };
        assert_eq!(frames.last(), Some(&Outbound::Control(unsent)));
        h.quiet().await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        assert!(Mock::log(&h.mock.synthesized)[0].contains("has a question open"));
        hear(&mut h, "Yes.").await;
        assert!(Mock::log(&h.mock.sent)[0].ends_with("Is it done?"));
    }

    #[tokio::test]
    async fn a_session_picked_by_hand_gets_what_is_said_next_not_what_was_said_before() {
        let mut h = at_a_desk().await;
        hear(&mut h, "Is it done?").await;
        let focus = VoiceClientMsg::Focus { session_id: "i".into() };
        h.inbound.send(Inbound::Control(focus)).await.unwrap();
        let moved = |f: &Outbound| matches!(f, Outbound::Control(VoiceServerMsg::Session { session_id, .. }) if session_id == "i");
        h.collect_until(moved).await;
        hear(&mut h, "And now?").await;
        assert_eq!(Mock::log(&h.mock.sent_to), [Some("a".to_owned()), Some("i".to_owned())]);
    }

    fn heir(id: &str, archived: bool) -> Heir {
        Heir { to: Named { id: id.into(), name: "Android 2".into(), helper: false }, archived }
    }

    async fn alone() -> Harness {
        let named = Named { id: "a".into(), name: "Android".into(), helper: false };
        let desk = Some(Arc::new(Mutex::new(Desk::alone(named))));
        start(Mock { echo: true, desk, ..Mock::default() }, Prefs::default()).await
    }

    async fn supersede(h: &Harness, heir: Heir) {
        h.mock.heirs.lock().unwrap().push(("a".into(), heir.clone()));
        h.signals.send(Signal::Superseded { from: "a".into(), heir }).await.unwrap();
    }

    fn ids(h: &Harness) -> Vec<String> {
        Mock::log(&h.mock.sent_to).into_iter().flatten().collect()
    }

    #[tokio::test]
    async fn the_conversation_goes_on_with_the_follow_up_and_says_so_once() {
        let mut h = alone().await;
        hear(&mut h, "Is it done?").await;
        h.signals.send(of("a", Signal::Text("Yes.".into()))).await.unwrap();
        h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        supersede(&h, heir("a2", true)).await;
        supersede(&h, heir("a2", true)).await;
        let frames = h.quiet().await;
        let follows = VoiceServerMsg::Session {
            session_id: "a2".into(),
            name: "Android 2".into(),
            follows: true,
        };
        assert_eq!(frames.iter().filter(|f| **f == Outbound::Control(follows.clone())).count(), 1);
        hear(&mut h, "And now?").await;
        h.signals.send(of("a2", Signal::Text("Now too.".into()))).await.unwrap();
        h.quiet().await;
        assert_eq!(ids(&h), ["a", "a2"], "an answered message is not sent again");
        assert_eq!(
            Mock::log(&h.mock.synthesized),
            ["Yes.", "I go on in a new session.", "Now too."]
        );
    }

    #[tokio::test]
    async fn what_the_archived_session_never_answered_is_said_again_to_the_follow_up() {
        let mut h = alone().await;
        hear(&mut h, "Is it done?").await;
        supersede(&h, heir("a2", true)).await;
        h.quiet().await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(ids(&h), ["a", "a2"]);
        assert_eq!(sent[0], sent[1]);
    }

    #[tokio::test]
    async fn a_message_said_before_the_news_arrives_goes_to_the_follow_up_only() {
        let mut h = alone().await;
        h.mock.heirs.lock().unwrap().push(("a".into(), heir("a2", true)));
        hear(&mut h, "Is it done?").await;
        supersede(&h, heir("a2", true)).await;
        h.quiet().await;
        assert_eq!(ids(&h), ["a2"]);
        h.signals.send(of("a2", Signal::Text("Done.".into()))).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized).last().map(String::as_str), Some("Done."));
    }

    #[tokio::test]
    async fn a_session_still_at_work_answers_before_the_conversation_goes_on() {
        let mut h = alone().await;
        hear(&mut h, "Is it done?").await;
        h.signals.send(of("a", turn_start())).await.unwrap();
        supersede(&h, heir("a2", false)).await;
        h.quiet().await;
        assert!(Mock::log(&h.mock.synthesized).is_empty());
        h.signals.send(of("a", Signal::Text("Yes.".into()))).await.unwrap();
        h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), ["Yes.", "I go on in a new session."]);
        assert_eq!(ids(&h), ["a"]);
    }

    #[tokio::test]
    async fn a_message_that_starts_the_follow_up_is_not_sent_again() {
        let mut h = alone().await;
        h.mock.hands_over.store(true, Ordering::SeqCst);
        hear(&mut h, "Is it done?").await;
        hear(&mut h, "And the tests?").await;
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), ["A new session takes over.", "One moment."]);
        h.mock.hands_over.store(false, Ordering::SeqCst);
        supersede(&h, heir("a2", true)).await;
        h.quiet().await;
        assert_eq!(ids(&h), ["a", "a"], "the server passed both on");
        h.signals.send(of("a2", Signal::Text("Both are done.".into()))).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized)[2..], ["Both are done."]);
    }

    async fn keeping(id: Uuid) -> Harness {
        let named = Named { id: "a".into(), name: "Android".into(), helper: false };
        let desk = Some(Arc::new(Mutex::new(Desk::alone(named))));
        let mock = Mock { echo: true, desk, keeps: Some(id), ..Mock::default() };
        start(mock, Prefs::default()).await
    }

    async fn settle(h: &Harness, id: Uuid, session: &str, fate: VoiceFate) {
        h.signals.send(Signal::Settled { id, session: session.into(), fate }).await.unwrap();
    }

    fn told(sent: bool, quiet: bool) -> Outbound {
        Outbound::Control(VoiceServerMsg::Delivered { utterances: 1, sent, quiet })
    }

    fn is_handed(f: &Outbound) -> bool {
        matches!(f, Outbound::Control(VoiceServerMsg::Handed { .. }))
    }

    fn received(session: &str, id: Uuid) -> Outbound {
        let (session_id, turn_id) = (session.to_owned(), id.to_string());
        Outbound::Control(VoiceServerMsg::Received { session_id, turn_id })
    }

    #[tokio::test]
    async fn the_page_hears_which_session_has_the_words_and_under_which_turn() {
        let id = Uuid::new_v4();
        let mut h = keeping(id).await;
        let frames = hear(&mut h, "Is it done?").await;
        let text = Mock::log(&h.mock.sent).remove(0);
        assert!(text.ends_with("Is it done?"), "{text}");
        let handed = OnItsWay { session_id: "a".into(), id, text, instruction: false };
        let at = |f: &Outbound| frames.iter().position(|g| g == f);
        let handed = at(&Outbound::Control(handed.into()));
        assert!(handed.is_some() && handed < at(&told(true, true)), "{frames:?}");
        settle(&h, id, "a2", VoiceFate::Arrived).await;
        assert!(h.quiet().await.contains(&received("a2", id)), "where it went in the end");
    }

    #[tokio::test]
    async fn a_message_that_starts_a_follow_up_is_told_as_its_instruction() {
        let mut h = alone().await;
        h.mock.hands_over.store(true, Ordering::SeqCst);
        let frames = hear(&mut h, "Is it done?").await;
        let instruction = frames.iter().any(|f| {
            matches!(f, Outbound::Control(VoiceServerMsg::Handed { instruction: true, .. }))
        });
        assert!(instruction, "{frames:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn what_is_still_on_its_way_is_told_again_on_the_next_connection() {
        let message = OnItsWay {
            session_id: "a".into(),
            id: Uuid::new_v4(),
            text: "Is it done?".into(),
            instruction: false,
        };
        let mock = Arc::new(Mock { on_their_way: vec![message.clone()], ..Mock::default() });
        let mut h = connect(mock, Prefs::default());
        let resume = |again| {
            Inbound::Control(VoiceClientMsg::Resume {
                conversation: "c".into(),
                utterances: 0,
                again,
                heard: String::new(),
                ticket: None,
                device: None,
                silent: false,
                plays: false,
            })
        };
        let resumed = |f: &Outbound| matches!(f, Outbound::Control(VoiceServerMsg::Resumed { .. }));
        h.inbound.send(resume(false)).await.unwrap();
        let first = h.collect_until(resumed).await;
        assert!(!first.iter().any(is_handed), "a call that starts has sent nothing: {first:?}");
        h.inbound.send(resume(true)).await.unwrap();
        let frames = h.collect_until(resumed).await;
        assert!(frames.contains(&Outbound::Control(message.into())), "{frames:?}");
    }

    #[tokio::test]
    async fn a_message_counts_as_sent_once_its_daemon_has_confirmed_it() {
        let id = Uuid::new_v4();
        let mut h = keeping(id).await;
        let frames = hear(&mut h, "Is it done?").await;
        assert_eq!(frames.last(), Some(&told(true, true)), "dealt with, and not called sent");
        assert!(!h.quiet().await.contains(&told(true, false)));
        settle(&h, id, "a", VoiceFate::Arrived).await;
        assert!(h.quiet().await.contains(&told(true, false)));
        settle(&h, id, "a", VoiceFate::Arrived).await;
        assert!(!h.quiet().await.contains(&told(true, false)), "said once");
    }

    #[tokio::test]
    async fn a_confirmation_ahead_of_the_loop_is_not_missed() {
        let id = Uuid::new_v4();
        let mut h = keeping(id).await;
        settle(&h, id, "a", VoiceFate::Arrived).await;
        assert_eq!(h.quiet().await, [received("a", id)]);
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Is it done?"))).await.unwrap();
        assert!(h.quiet().await.contains(&told(true, false)));
    }

    #[tokio::test]
    async fn the_user_sees_and_hears_that_a_message_waits_and_that_it_is_lost() {
        let id = Uuid::new_v4();
        let mut h = keeping(id).await;
        hear(&mut h, "Is it done?").await;
        settle(&h, id, "a", VoiceFate::Waiting).await;
        h.quiet().await;
        let heard = Mock::log(&h.mock.synthesized).join(" ");
        assert!(heard.starts_with("Android can't be reached."), "{heard}");
        settle(&h, id, "a", VoiceFate::Lost { text: "Is it done?".into() }).await;
        let frames = h.quiet().await;
        let lost = VoiceServerMsg::Undelivered {
            session_id: "a".into(),
            text: "Is it done?".into(),
            turn_id: Some(id.to_string()),
        };
        assert!(frames.contains(&Outbound::Control(lost)), "{frames:?}");
        assert!(!frames.contains(&told(true, false)), "{frames:?}");
        let heard = Mock::log(&h.mock.synthesized).join(" ");
        assert!(heard.ends_with(NOT_DELIVERED), "{heard}");
    }

    #[tokio::test]
    async fn a_message_that_could_not_even_be_kept_goes_back_to_the_user() {
        let named = Named { id: "a".into(), name: "Android".into(), helper: false };
        let desk = Some(Arc::new(Mutex::new(Desk::alone(named))));
        let mock = Mock { echo: true, desk, refuses: true, ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        h.inbound.send(Inbound::Audio(Bytes::from_static(b"Is it done?"))).await.unwrap();
        let frames = h.quiet().await;
        let lost = VoiceServerMsg::Undelivered {
            session_id: "a".into(),
            text: "Is it done?".into(),
            turn_id: None,
        };
        assert!(frames.contains(&Outbound::Control(lost)), "{frames:?}");
        assert!(!frames.iter().any(is_handed), "it never left: {frames:?}");
        let counted = VoiceServerMsg::Delivered { utterances: 1, sent: false, quiet: true };
        assert!(frames.contains(&Outbound::Control(counted)), "not to be said again: {frames:?}");
        assert!(Mock::log(&h.mock.synthesized).join(" ").ends_with(NOT_DELIVERED));
    }

    #[tokio::test]
    async fn a_kept_message_is_not_sent_again_by_the_loop_when_its_session_is_followed_up() {
        let id = Uuid::new_v4();
        let mut h = keeping(id).await;
        hear(&mut h, "Is it done?").await;
        supersede(&h, heir("a2", true)).await;
        h.quiet().await;
        assert_eq!(ids(&h), ["a"], "the server takes it to the follow-up");
    }

    #[tokio::test(start_paused = true)]
    async fn a_kept_message_is_not_said_again_on_the_next_connection() {
        let id = Uuid::new_v4();
        let mock = Arc::new(Mock { echo: true, keeps: Some(id), ..Mock::default() });
        let (mut dead, _) = resume(&mock, "c", 0).await;
        say(&dead, "One.").await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        let frames = dead.quiet().await;
        assert!(frames.contains(&told(true, true)), "{frames:?}");
        assert!(!frames.contains(&told(true, false)), "nobody has confirmed it: {frames:?}");
        let (_next, dealt) = resume(&mock, "c", 0).await;
        assert_eq!(dealt, 1, "it is the server's to deliver, confirmed or not");
        assert_eq!(Mock::log(&mock.sent).len(), 1);
    }

    #[tokio::test]
    async fn a_follow_up_that_fails_leaves_the_conversation_where_it_was() {
        let mut h = alone().await;
        h.mock.hands_over.store(true, Ordering::SeqCst);
        hear(&mut h, "Is it done?").await;
        h.quiet().await;
        h.signals.send(of("a", Signal::Text("Yes.".into()))).await.unwrap();
        h.signals.send(of("a", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized).last().map(String::as_str), Some("Yes."));
        h.mock.hands_over.store(false, Ordering::SeqCst);
        hear(&mut h, "Good.").await;
        assert_eq!(ids(&h), ["a", "a"]);
    }

    #[tokio::test]
    async fn a_message_already_being_worked_on_is_not_said_again() {
        let mut h = alone().await;
        hear(&mut h, "Deploy it.").await;
        h.quiet().await;
        let prompt = Mock::log(&h.mock.sent).remove(0);
        h.signals.send(of("a", Signal::TurnStart(prompt))).await.unwrap();
        supersede(&h, heir("a2", true)).await;
        h.quiet().await;
        assert_eq!(ids(&h), ["a"]);
        assert_eq!(Mock::log(&h.mock.synthesized), ["I go on in a new session."]);
        hear(&mut h, "Is it out?").await;
        assert_eq!(ids(&h), ["a", "a2"]);
    }

    #[tokio::test]
    async fn another_turn_of_the_session_does_not_count_as_received() {
        let mut h = alone().await;
        hear(&mut h, "Deploy it.").await;
        h.quiet().await;
        h.signals.send(of("a", Signal::TurnStart("<task-notification>".into()))).await.unwrap();
        supersede(&h, heir("a2", true)).await;
        h.quiet().await;
        assert_eq!(ids(&h), ["a", "a2"]);
    }

    /// The user talks over what `session`, whose turn nobody here saw begin, says.
    async fn talk_over_the_turn_of(h: &mut Harness, session: &str) {
        let text = |t: &str| of(session, Signal::Text(t.into()));
        h.signals.send(text("The first part.")).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"The first part."))).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        h.quiet().await;
        h.signals.send(text("The second part.")).await.unwrap();
        h.signals.send(of(session, Signal::TurnEnd)).await.unwrap();
        let frames = h.quiet().await;
        assert!(!frames.iter().any(|f| matches!(f, Outbound::Audio(_))), "{frames:?}");
        h.signals.send(of(session, Signal::TurnStart("Go on.".into()))).await.unwrap();
        h.signals.send(text("The next answer.")).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"The next answer."))).await;
    }

    #[tokio::test]
    async fn talking_over_a_turn_that_began_before_the_connection_stops_it() {
        for at_work in [true, false] {
            let named = Named { id: "w".into(), name: String::new(), helper: false };
            let mock = Arc::new(Mock {
                desk: Some(Arc::new(Mutex::new(Desk::alone(named)))),
                at_work: Mutex::new(if at_work { vec!["w".into()] } else { Vec::new() }),
                ..Mock::default()
            });
            let (mut h, _) = resume(&mock, "c", 0).await;
            let mode = r#"{"type":"mode","barge_in":true}"#;
            h.inbound.send(Inbound::Control(serde_json::from_str(mode).unwrap())).await.unwrap();
            if at_work {
                talk_over_the_turn_of(&mut h, "w").await;
            } else {
                h.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
                h.quiet().await;
            }
            assert_eq!(Mock::log(&h.mock.interrupts), u32::from(at_work));
        }
    }

    #[tokio::test]
    async fn talking_over_a_session_that_was_at_work_when_it_was_picked_stops_it() {
        let mut h = bubbles().await;
        h.mock.at_work.lock().unwrap().push("h".into());
        let mode = r#"{"type":"mode","barge_in":true}"#;
        h.inbound.send(Inbound::Control(serde_json::from_str(mode).unwrap())).await.unwrap();
        let focus = VoiceClientMsg::Focus { session_id: "h".into() };
        h.inbound.send(Inbound::Control(focus)).await.unwrap();
        h.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"Home."))).await;
        talk_over_the_turn_of(&mut h, "h").await;
        assert_eq!(Mock::log(&h.mock.interrupts), 1);
    }

    async fn bubbles() -> Harness {
        let named = Named { id: "w".into(), name: "A long title".into(), helper: false };
        let desk = Some(Arc::new(Mutex::new(Desk::new(named, Vec::new()))));
        let h = start(Mock { echo: true, desk, ..Mock::default() }, Prefs::default()).await;
        let session = |id: &str, name: &str, voice: Option<&str>| VoiceSession {
            id: id.into(),
            name: name.into(),
            voice: voice.map(str::to_owned),
        };
        let sessions = vec![session("w", "Work", None), session("h", "Home", Some("juno"))];
        h.inbound.send(Inbound::Control(VoiceClientMsg::Roster { sessions })).await.unwrap();
        h
    }

    async fn say_to(h: &Harness, text: &'static str) {
        h.inbound.send(Inbound::Audio(Bytes::from_static(text.as_bytes()))).await.unwrap();
    }

    fn is_hold(f: &Outbound) -> bool {
        matches!(f, Outbound::Control(VoiceServerMsg::Hold { session_id, .. }) if session_id == "h")
    }

    #[tokio::test]
    async fn the_first_message_after_a_spoken_switch_can_be_taken_back_for_a_second() {
        let mut h = bubbles().await;
        say_to(&h, "Home, is it done?").await;
        h.collect_until(is_hold).await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::Cancel {})).await.unwrap();
        tokio::time::sleep(TAKE_BACK + Duration::from_millis(300)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        say_to(&h, "Work, is it done?").await;
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Hold { .. }))).await;
        assert!(Mock::log(&h.mock.sent).is_empty(), "not before the second is over");
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Delivered { .. }))).await;
        assert_eq!(ids(&h), ["w"]);
        assert!(Mock::log(&h.mock.sent)[0].ends_with("is it done?"));
    }

    #[tokio::test]
    async fn stop_takes_it_back_and_anything_else_lets_it_go_first() {
        let mut h = bubbles().await;
        say_to(&h, "Home, is it done?").await;
        h.collect_until(is_hold).await;
        say_to(&h, "Stop.").await;
        tokio::time::sleep(TAKE_BACK + Duration::from_millis(300)).await;
        assert!(Mock::log(&h.mock.sent).is_empty());
        say_to(&h, "Work, is it done?").await;
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Hold { .. }))).await;
        say_to(&h, "And the tests?").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let sent = Mock::log(&h.mock.sent);
        assert_eq!(sent.len(), 2);
        assert!(sent[0].ends_with("is it done?") && sent[1].ends_with("And the tests?"));
    }

    #[tokio::test]
    async fn what_was_taken_back_in_time_is_not_corrected_afterwards() {
        for by_hand in [true, false] {
            let mut h = bubbles().await;
            say_to(&h, "Home, push the branch.").await;
            h.collect_until(is_hold).await;
            if by_hand {
                h.inbound.send(Inbound::Control(VoiceClientMsg::Cancel {})).await.unwrap();
            } else {
                say_to(&h, "Stop.").await;
            }
            tokio::time::sleep(TAKE_BACK + Duration::from_millis(300)).await;
            say_to(&h, "No, I meant Work.").await;
            h.quiet().await;
            let sent = Mock::log(&h.mock.sent);
            assert!(sent.is_empty(), "Home never got it, by hand {by_hand}: {sent:?}");
        }
    }

    #[tokio::test]
    async fn what_was_held_back_with_a_no_goes_to_whom_it_was_meant_for() {
        let mut h = bubbles().await;
        say_to(&h, "Home, push the branch.").await;
        h.collect_until(is_hold).await;
        say_to(&h, "No.").await;
        h.collect_until(is_delivered).await;
        say_to(&h, "No, I meant Work.").await;
        tokio::time::sleep(TAKE_BACK + Duration::from_millis(300)).await;
        assert_eq!(ids(&h), ["w"], "and Home is not told to ignore anything");
        assert!(Mock::log(&h.mock.sent)[0].ends_with("push the branch."));
    }

    #[tokio::test(start_paused = true)]
    async fn stop_takes_it_back_although_it_is_held_for_more_words() {
        let named =
            |id: &str, name: &str| Named { id: id.into(), name: name.into(), helper: false };
        let mut desk = Desk::new(named("w", "Work"), Vec::new());
        desk.fix(vec![(named("w", "Work"), None), (named("h", "Home"), None)]);
        let desk = Some(Arc::new(Mutex::new(desk)));
        let mut h = start(Mock { echo: true, desk, ..Mock::default() }, merging()).await;
        say_to(&h, "Home, push the branch.").await;
        h.collect_until(is_hold).await;
        say_to(&h, "Stop.").await;
        tokio::time::sleep(MERGE_GRACE + TAKE_BACK * 2).await;
        assert!(ids(&h).is_empty(), "{:?}", Mock::log(&h.mock.sent));
    }

    #[tokio::test]
    async fn first_words_of_a_follow_up_do_not_count_as_its_answer() {
        let mut h = alone().await;
        hear(&mut h, "Is it done?").await;
        supersede(&h, heir("a2", false)).await;
        h.signals.send(of("a2", Signal::Text("Let me look.".into()))).await.unwrap();
        supersede(&h, heir("a2", true)).await;
        h.quiet().await;
        assert!(Mock::log(&h.mock.synthesized).contains(&"Let me look.".to_owned()));
        let from = "a2".to_owned();
        h.signals.send(Signal::Superseded { from, heir: heir("a3", true) }).await.unwrap();
        h.quiet().await;
        assert_eq!(ids(&h), ["a", "a2", "a3"], "nobody has answered it yet");
    }

    #[test]
    fn what_a_stream_missed_keeps_its_lines() {
        let block = "Here it is:\n\n| a | b |\n|---|---|\n\nTake the second one.";
        let (_, missed) = reconcile("Here it is:\n", block);
        let mut sentences = SentenceBuffer::default();
        sentences.push(&missed);
        assert_eq!(sentences.flush(), ["Take the second one."]);
    }

    #[tokio::test]
    async fn an_unclear_call_is_answered_with_a_tap() {
        let mut h = bubbles().await;
        say_to(&h, "Home what is left?").await;
        let ask = VoiceServerMsg::Ask {
            text: "Home what is left?".into(),
            sessions: vec!["h".into(), "w".into()],
        };
        h.collect_until(|f| *f == Outbound::Control(ask.clone())).await;
        let answer = VoiceClientMsg::Answer { session_id: "h".into() };
        h.inbound.send(Inbound::Control(answer)).await.unwrap();
        h.quiet().await;
        assert_eq!(ids(&h), ["h"]);
        assert!(Mock::log(&h.mock.sent)[0].ends_with("what is left?"));
    }

    #[tokio::test]
    async fn a_waiting_answer_is_shown_and_read_in_its_own_voice_when_picked() {
        let mut h = bubbles().await;
        h.quiet().await;
        h.signals.send(of("h", Signal::Text("The backup is finished.".into()))).await.unwrap();
        h.signals.send(of("h", Signal::TurnEnd)).await.unwrap();
        let waiting = VoiceServerMsg::Waiting { sessions: vec!["h".into()] };
        h.collect_until(|f| *f == Outbound::Control(waiting.clone())).await;
        h.quiet().await;
        assert!(Mock::log(&h.mock.synthesized).is_empty(), "it waits without a word");
        let focus = VoiceClientMsg::Focus { session_id: "h".into() };
        h.inbound.send(Inbound::Control(focus)).await.unwrap();
        let frames = h.quiet().await;
        let said: Vec<_> = frames
            .iter()
            .filter_map(|f| match f {
                Outbound::Control(VoiceServerMsg::SpeakStart { text, session_id, .. }) => {
                    Some((text.as_str(), session_id.as_deref()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(said, [("Home.", Some("h")), ("The backup is finished.", Some("h"))]);
        let voices = frames.iter().filter_map(|f| match f {
            Outbound::Control(VoiceServerMsg::SpeakStart { voice, .. }) => voice.as_deref(),
            _ => None,
        });
        assert_eq!(voices.collect::<Vec<_>>(), ["juno", "juno"], "the browser knows its speed");
        assert_eq!(Mock::log(&h.mock.voices), [Some("juno".to_owned()), Some("juno".to_owned())]);
        let none = VoiceServerMsg::Waiting { sessions: Vec::new() };
        assert!(frames.contains(&Outbound::Control(none)));
    }

    #[tokio::test]
    async fn a_follow_up_in_the_back_keeps_its_short_name() {
        let mut h = bubbles().await;
        h.quiet().await;
        let heir = Heir {
            to: Named { id: "h2".into(), name: "Another long title".into(), helper: false },
            archived: true,
        };
        h.signals.send(Signal::Superseded { from: "h".into(), heir }).await.unwrap();
        let known = VoiceServerMsg::Superseded { from: "h".into(), to: "h2".into() };
        h.collect_until(|f| *f == Outbound::Control(known.clone())).await;
        say_to(&h, "Switch to home.").await;
        let moved = VoiceServerMsg::Session {
            session_id: "h2".into(),
            name: "Home".into(),
            follows: false,
        };
        h.collect_until(|f| *f == Outbound::Control(moved.clone())).await;
    }

    fn ups(frames: &[Outbound]) -> Vec<(String, Option<u32>)> {
        let up = |f: &Outbound| match f {
            Outbound::Control(VoiceServerMsg::SpeakStart { text, up, .. }) => {
                Some((text.clone(), *up))
            }
            _ => None,
        };
        frames.iter().filter_map(up).collect()
    }

    fn speak_up(id: &str, lines: &[&str]) -> Inbound {
        Inbound::Control(VoiceClientMsg::SpeakUp {
            session_id: id.into(),
            lines: lines.iter().map(|l| (*l).to_owned()).collect(),
        })
    }

    #[tokio::test]
    async fn a_session_speaks_up_by_name_in_its_own_voice_and_the_talk_stays() {
        let mut h = bubbles().await;
        let queued = Queued {
            id: "n1".into(),
            session_id: "h".into(),
            text: "The backup failed.".into(),
            urgent: true,
            replaces: false,
        };
        h.signals.send(Signal::Queued(queued)).await.unwrap();
        let told = VoiceServerMsg::Queued {
            id: "n1".into(),
            session_id: "h".into(),
            text: "The backup failed.".into(),
            urgent: true,
            replaces: false,
        };
        h.collect_until(|f| *f == Outbound::Control(told.clone())).await;
        assert!(Mock::log(&h.mock.synthesized).is_empty(), "the browser says when");
        h.inbound.send(speak_up("h", &["The backup failed.", "Shall I retry?"])).await.unwrap();
        let said = ups(&h.quiet().await);
        let line = |text: &str, up| (text.to_owned(), Some(up));
        assert_eq!(
            said,
            [line("Home here.", 0), line("The backup failed.", 1), line("Shall I retry?", 2)]
        );
        assert_eq!(Mock::log(&h.mock.voices), vec![Some("juno".to_owned()); 3]);
        say_to(&h, "What is left?").await;
        h.quiet().await;
        assert_eq!(ids(&h), ["w"], "the talk did not move");
        h.inbound.send(speak_up("w", &["Done."])).await.unwrap();
        assert_eq!(ups(&h.quiet().await), [line("Done.", 1)], "no name in one's own talk");
        h.inbound.send(speak_up("x", &["Let me in."])).await.unwrap();
        assert!(ups(&h.quiet().await).is_empty(), "not in the call");
    }

    #[tokio::test]
    async fn an_answer_to_the_session_that_spoke_up_goes_there() {
        let mut h = bubbles().await;
        let start = |to: Option<&str>| {
            Inbound::Control(VoiceClientMsg::SpeechStart { to: to.map(str::to_owned) })
        };
        h.inbound.send(start(Some("h"))).await.unwrap();
        h.inbound.send(Inbound::Control(VoiceClientMsg::SpeechDrop {})).await.unwrap();
        say_to(&h, "What is left?").await;
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Delivered { .. }))).await;
        h.inbound.send(start(Some("h"))).await.unwrap();
        say_to(&h, "Yes, retry it.").await;
        h.collect_until(is_hold).await;
        tokio::time::sleep(TAKE_BACK + Duration::from_millis(300)).await;
        assert_eq!(ids(&h), ["w", "h"], "a cough is no answer");
    }

    fn starts(to: Option<&str>) -> Inbound {
        Inbound::Control(VoiceClientMsg::SpeechStart { to: to.map(str::to_owned) })
    }

    fn is_delivered(f: &Outbound) -> bool {
        matches!(f, Outbound::Control(VoiceServerMsg::Delivered { .. }))
    }

    /// A door was taken for speech that answers Home, and nothing was heard in
    /// it: minutes later the user speaks with Work.
    #[tokio::test]
    async fn an_answer_that_came_to_nothing_does_not_send_the_next_message_there() {
        for announced in [false, true] {
            let mut h = bubbles().await;
            h.inbound.send(starts(Some("h"))).await.unwrap();
            if announced {
                h.inbound.send(starts(None)).await.unwrap();
            } else {
                say_to(&h, " ").await;
                h.collect_until(is_delivered).await;
            }
            say_to(&h, "Deploy it.").await;
            h.collect_until(is_delivered).await;
            assert_eq!(ids(&h), ["w"], "announced: {announced}");
        }
    }

    #[tokio::test]
    async fn an_answer_does_not_join_what_was_said_to_another() {
        let named =
            |id: &str, name: &str| Named { id: id.into(), name: name.into(), helper: false };
        let mut desk = Desk::new(named("w", "Work"), Vec::new());
        desk.fix(vec![(named("w", "Work"), None), (named("h", "Home"), None)]);
        let desk = Some(Arc::new(Mutex::new(desk)));
        let mut h = start(Mock { echo: true, desk, ..Mock::default() }, merging()).await;
        say_to(&h, "Deploy it.").await;
        h.inbound.send(starts(Some("h"))).await.unwrap();
        say_to(&h, "Yes, delete them.").await;
        h.collect_until(is_hold).await;
        tokio::time::sleep(TAKE_BACK + Duration::from_millis(300)).await;
        assert_eq!(ids(&h), ["w", "h"]);
    }

    #[tokio::test]
    async fn an_answer_to_a_session_that_is_gone_is_asked_about() {
        let mut h = bubbles().await;
        h.inbound.send(starts(Some("gone"))).await.unwrap();
        say_to(&h, "Yes, delete them.").await;
        h.collect_until(is_delivered).await;
        assert!(ids(&h).is_empty(), "several sessions: whose is it?");
        let mut h = alone().await;
        h.inbound.send(starts(Some("gone"))).await.unwrap();
        say_to(&h, "Yes, delete them.").await;
        h.collect_until(is_delivered).await;
        assert!(ids(&h).is_empty(), "one session: it was not for this one");
        let mut h = bubbles().await;
        h.mock.heirs.lock().unwrap().push(("old".into(), heir("h", true)));
        h.inbound.send(starts(Some("old"))).await.unwrap();
        say_to(&h, "Yes, delete them.").await;
        h.collect_until(is_hold).await;
    }

    #[tokio::test]
    async fn a_hushed_session_says_nothing_more_and_the_reply_after_it_is_heard() {
        let named = Named { id: "w".into(), name: "Work".into(), helper: false };
        let desk = Some(Arc::new(Mutex::new(Desk::new(named, Vec::new()))));
        let mut h = start(Mock { stall: true, desk, ..Mock::default() }, Prefs::default()).await;
        h.inbound.send(speak_up("w", &["One.", "Two."])).await.unwrap();
        h.collect_until(is_speak_start).await;
        h.signals.send(of("w", Signal::Text("The reply.".into()))).await.unwrap();
        h.inbound.send(Inbound::Control(VoiceClientMsg::Hush {})).await.unwrap();
        let frames = h.collect_until(is_speak_start).await;
        assert_eq!(ups(&frames), [("The reply.".to_owned(), None)]);
    }

    #[tokio::test]
    async fn another_voice_and_name_count_from_the_next_sentence_on() {
        let mut h = bubbles().await;
        h.signals.send(of("w", Signal::Text("One.".into()))).await.unwrap();
        h.quiet().await;
        let session = |id: &str, name: &str, voice: &str| VoiceSession {
            id: id.into(),
            name: name.into(),
            voice: Some(voice.into()),
        };
        let sessions = vec![session("w", "Office", "milo"), session("h", "Home", "juno")];
        h.inbound.send(Inbound::Control(VoiceClientMsg::Roster { sessions })).await.unwrap();
        h.signals.send(of("w", Signal::Text("Two.".into()))).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.voices), [None, Some("milo".to_owned())]);
        say_to(&h, "Switch to home.").await;
        h.quiet().await;
        say_to(&h, "Switch to office.").await;
        let back = |f: &Outbound| {
            matches!(f, Outbound::Control(VoiceServerMsg::Session { session_id, name, .. })
                if session_id == "w" && name == "Office")
        };
        h.collect_until(back).await;
    }

    #[tokio::test]
    async fn a_session_the_user_may_not_use_is_not_in_the_call() {
        let named = Named { id: "w".into(), name: "Work".into(), helper: false };
        let desk = Some(Arc::new(Mutex::new(Desk::new(named, Vec::new()))));
        let mock = Mock { echo: true, desk, barred: vec!["x".into()], ..Mock::default() };
        let mut h = start(mock, Prefs::default()).await;
        let session =
            |id: &str, name: &str| VoiceSession { id: id.into(), name: name.into(), voice: None };
        let sessions = vec![session("w", "Work"), session("x", "Home")];
        h.inbound.send(Inbound::Control(VoiceClientMsg::Roster { sessions })).await.unwrap();
        h.quiet().await;
        let desk = h.mock.desk.clone().unwrap();
        assert!(at_desk(&desk, |d| d.knows("w") && !d.knows("x")));
        let focus = VoiceClientMsg::Focus { session_id: "x".into() };
        h.inbound.send(Inbound::Control(focus)).await.unwrap();
        h.inbound.send(speak_up("x", &["Psst."])).await.unwrap();
        h.signals.send(of("x", Signal::Text("A secret.".into()))).await.unwrap();
        h.signals.send(of("x", Signal::TurnEnd)).await.unwrap();
        h.quiet().await;
        assert!(Mock::log(&h.mock.synthesized).is_empty());
        assert_eq!(at_desk(&desk, |d| d.focus().id.clone()), "w");
    }

    #[tokio::test]
    async fn a_message_for_one_session_never_goes_to_the_follow_up_of_another() {
        let mut h = bubbles().await;
        say_to(&h, "Deploy it.").await;
        h.collect_until(|f| matches!(f, Outbound::Control(VoiceServerMsg::Delivered { .. }))).await;
        let focus = VoiceClientMsg::Focus { session_id: "h".into() };
        h.inbound.send(Inbound::Control(focus)).await.unwrap();
        h.quiet().await;
        let heir = Heir {
            to: Named { id: "h2".into(), name: "Home 2".into(), helper: false },
            archived: true,
        };
        h.signals.send(Signal::Superseded { from: "h".into(), heir }).await.unwrap();
        h.quiet().await;
        assert_eq!(ids(&h), ["w"]);
    }

    fn join(conversation: &str, ticket: Option<String>, silent: bool) -> Inbound {
        Inbound::Control(VoiceClientMsg::Resume {
            conversation: conversation.into(),
            utterances: 0,
            again: ticket.is_some(),
            heard: String::new(),
            ticket,
            device: Some(conversation.to_uppercase()),
            silent,
            plays: false,
        })
    }

    fn resumed(frames: &[Outbound]) -> String {
        let ticket = |f: &Outbound| match f {
            Outbound::Control(VoiceServerMsg::Resumed { ticket, .. }) => ticket.clone(),
            _ => None,
        };
        frames.iter().find_map(ticket).expect("a ticket")
    }

    fn is_moved(f: &Outbound) -> bool {
        matches!(f, Outbound::Control(VoiceServerMsg::Moved { .. }))
    }

    /// Two pages of one user, each with its own engine, on one pod.
    #[tokio::test]
    async fn the_device_used_last_speaks_and_goes_on_where_the_other_stopped() {
        let named = Named { id: "w".into(), name: "Work".into(), helper: false };
        let conversations = Arc::new(Conversations::default());
        let device = |c: &Arc<Conversations>| Mock {
            echo: true,
            desk: Some(Arc::new(Mutex::new(Desk::new(named.clone(), Vec::new())))),
            conversations: c.clone(),
            ..Mock::default()
        };
        let mut computer = start(device(&conversations), Prefs::default()).await;
        computer.inbound.send(join("computer", None, false)).await.unwrap();
        let ticket = resumed(&computer.quiet().await);
        let reply = "One is done. Two is done. Three is done.";
        computer.signals.send(of("w", Signal::Text(reply.into()))).await.unwrap();
        computer.quiet().await;

        let mut phone = start(device(&conversations), Prefs::default()).await;
        phone.inbound.send(join("phone", None, false)).await.unwrap();
        phone.quiet().await;
        let told = VoiceServerMsg::Moved { device: Some("PHONE".into()), ended: false };
        assert!(computer.quiet().await.contains(&Outbound::Control(told)));
        let queued = VoiceQueued {
            id: "n".into(),
            session_id: "w".into(),
            text: "Later.".into(),
            urgent: false,
        };
        let unheard = VoiceClientMsg::Unheard { last: Some("1-1".into()), queued: vec![queued] };
        computer.inbound.send(Inbound::Control(unheard)).await.unwrap();
        computer.quiet().await;
        let parted = Mock::log(&computer.mock.parted);
        let Parting::Lines { session, heard, lines } = parted[0].clone() else { panic!() };
        assert_eq!((session.as_str(), heard.as_str()), ("w", "One is done."));
        assert_eq!(lines, ["Two is done.", "Three is done."]);
        assert!(matches!(&parted[1], Parting::Queued(q) if q.text == "Later."));

        phone.signals.send(Signal::HandedOff { session, heard, lines }).await.unwrap();
        let more = Block::from("One is done. Two is done. Three is done. Four is done.");
        phone.signals.send(of("w", Signal::Text(more.clone()))).await.unwrap();
        phone.quiet().await;
        computer.signals.send(of("w", Signal::Text(more))).await.unwrap();
        computer.quiet().await;
        assert_eq!(
            Mock::log(&phone.mock.synthesized),
            ["Two is done.", "Three is done.", "Four is done."]
        );
        assert_eq!(Mock::log(&computer.mock.synthesized).len(), 3, "it is quiet from then on");

        let mut back = start(device(&conversations), Prefs::default()).await;
        back.inbound.send(join("computer", Some(ticket), false)).await.unwrap();
        assert!(back.quiet().await.iter().any(is_moved), "a page that reconnects is no use");
        back.signals.send(of("w", Signal::Text("Five.".into()))).await.unwrap();
        back.quiet().await;
        assert!(Mock::log(&back.mock.synthesized).is_empty());
        say_to(&back, "Deploy it.").await;
        back.quiet().await;
        assert_eq!(ids(&back), ["w"], "what was said there is still delivered");
        assert!(!phone.quiet().await.iter().any(is_moved));

        let mut late = start(device(&conversations), Prefs::default()).await;
        late.inbound.send(join("late", None, true)).await.unwrap();
        late.quiet().await;
        assert!(!phone.quiet().await.iter().any(is_moved), "last words take no voice");
    }

    /// The page ended it while it had no connection, and says so on the next.
    #[tokio::test]
    async fn a_call_that_ended_offline_leaves_the_voice_to_another_device() {
        let conversations = Arc::new(Conversations::default());
        let mut computer = start(at_work(&conversations), Prefs::default()).await;
        computer.inbound.send(join("computer", None, false)).await.unwrap();
        let ticket = resumed(&computer.quiet().await);
        drop(computer);
        let mut phone = start(at_work(&conversations), Prefs::default()).await;
        phone.inbound.send(join("phone", None, false)).await.unwrap();
        phone.quiet().await;
        drop(phone);
        let mut late = start(at_work(&conversations), Prefs::default()).await;
        late.inbound.send(join("phone", None, true)).await.unwrap();
        late.inbound.send(Inbound::Control(VoiceClientMsg::End {})).await.unwrap();
        late.quiet().await;
        let mut back = start(at_work(&conversations), Prefs::default()).await;
        back.inbound.send(join("computer", Some(ticket), false)).await.unwrap();
        assert!(!back.quiet().await.iter().any(is_moved), "it speaks again");
    }

    fn at_work(conversations: &Arc<Conversations>) -> Mock {
        let named = Named { id: "w".into(), name: "Work".into(), helper: false };
        Mock {
            echo: true,
            desk: Some(Arc::new(Mutex::new(Desk::new(named, Vec::new())))),
            conversations: conversations.clone(),
            ..Mock::default()
        }
    }

    fn again(heard: &str) -> Inbound {
        Inbound::Control(VoiceClientMsg::Resume {
            conversation: "phone".into(),
            utterances: 0,
            again: true,
            heard: heard.into(),
            ticket: None,
            device: None,
            silent: false,
            plays: false,
        })
    }

    #[tokio::test]
    async fn an_answer_is_read_to_its_end_over_a_lost_connection() {
        let reply = "One is done. Two is done. Three is done.";
        for (closed, heard, rest) in [
            (true, "One is done.", vec!["Two is done.", "Three is done."]),
            (true, "One is done.\nTwo is done.\nThree is done.", vec![]),
            (true, "", vec!["One is done.", "Two is done.", "Three is done."]),
            (false, "One is done.", vec!["Two is done.", "Three is done."]),
        ] {
            let conversations = Arc::new(Conversations::default());
            let mut before = start(at_work(&conversations), Prefs::default()).await;
            before.inbound.send(join("phone", None, false)).await.unwrap();
            before.signals.send(of("w", Signal::Text("Of an older answer.".into()))).await.unwrap();
            before.quiet().await;
            say_to(&before, "And now?").await;
            before.collect_until(is_delivered).await;
            before.signals.send(of("w", Signal::Text(reply.into()))).await.unwrap();
            before.quiet().await;
            let parted = before.mock.clone();
            if closed {
                let Harness { inbound, signals, _task: task, .. } = before;
                if heard.is_empty() {
                    drop(signals);
                } else {
                    drop(inbound);
                }
                task.await.unwrap();
            }
            let mut next = start(at_work(&conversations), Prefs::default()).await;
            next.inbound.send(again(heard)).await.unwrap();
            next.quiet().await;
            if !closed {
                let left = Mock::log(&parted.parted);
                let [Parting::Lines { session, heard, lines }] = &left[..] else {
                    panic!("{left:?}")
                };
                let (session, heard, lines) = (session.clone(), heard.clone(), lines.clone());
                next.signals.send(Signal::HandedOff { session, heard, lines }).await.unwrap();
                next.quiet().await;
            }
            assert_eq!(Mock::log(&next.mock.synthesized), rest, "{closed} {heard:?}");
            next.signals.send(of("w", Signal::Text(reply.into()))).await.unwrap();
            next.quiet().await;
            assert_eq!(Mock::log(&next.mock.synthesized), rest, "the block comes late");
        }
    }

    /// A connection of the call "phone" with two sessions, "w" in focus.
    async fn connection(conversations: &Arc<Conversations>, again: bool) -> (Harness, bool) {
        let mut h = start(at_work(conversations), Prefs::default()).await;
        let session =
            |id: &str, name: &str| VoiceSession { id: id.into(), name: name.into(), voice: None };
        let sessions = vec![session("w", "Work"), session("h", "Home")];
        h.inbound.send(Inbound::Control(VoiceClientMsg::Roster { sessions })).await.unwrap();
        let ticket = again.then(|| "1".to_owned());
        h.inbound.send(join("phone", ticket, false)).await.unwrap();
        let resumed = |f: &Outbound| matches!(f, Outbound::Control(VoiceServerMsg::Resumed { .. }));
        h.collect_until(resumed).await;
        let marks = h.quiet().await.into_iter().filter_map(|f| match f {
            Outbound::Control(VoiceServerMsg::Waiting { sessions }) => Some(sessions),
            _ => None,
        });
        let marks: Vec<_> = marks.collect();
        assert_eq!(marks.len(), usize::from(again), "the page is told once: {marks:?}");
        (h, marks.last().is_some_and(|ids| ids == &["h"]))
    }

    async fn cut(h: Harness) {
        let Harness { inbound, _task: task, .. } = h;
        drop(inbound);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn an_answer_that_waits_is_heard_after_a_lost_connection() {
        for over in [true, false] {
            let conversations = Arc::new(Conversations::default());
            let (mut before, _) = connection(&conversations, false).await;
            before.signals.send(of("h", Signal::Text("It is done.".into()))).await.unwrap();
            if over {
                before.signals.send(of("h", Signal::TurnEnd)).await.unwrap();
            }
            before.quiet().await;
            cut(before).await;
            let (mut next, marked) = connection(&conversations, true).await;
            assert_eq!(marked, over);
            if !over {
                next.signals.send(of("h", Signal::TurnEnd)).await.unwrap();
                next.quiet().await;
            }
            let focus = VoiceClientMsg::Focus { session_id: "h".into() };
            next.inbound.send(Inbound::Control(focus)).await.unwrap();
            next.collect_until(|f| *f == Outbound::Audio(Bytes::from_static(b"It is done."))).await;
            cut(next).await;
            assert!(!connection(&conversations, true).await.1, "heard once");
        }
    }

    /// On a thread of its own: a desk that waits for itself would hold up the timer
    /// that is to notice it, too.
    #[test]
    fn a_second_resume_over_one_connection_is_answered_and_keeps_what_waits() {
        let (done, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build();
            let marks = runtime.unwrap().block_on(async {
                let (mut h, _) = connection(&Arc::default(), false).await;
                h.signals.send(of("h", Signal::Text("It is done.".into()))).await.unwrap();
                h.signals.send(of("h", Signal::TurnEnd)).await.unwrap();
                h.quiet().await;
                h.inbound.send(join("phone", Some("1".into()), false)).await.unwrap();
                let resumed =
                    |f: &Outbound| matches!(f, Outbound::Control(VoiceServerMsg::Resumed { .. }));
                h.collect_until(resumed).await;
                h.quiet().await
            });
            let _ = done.send(marks);
        });
        let frames = told.recv_timeout(Duration::from_secs(20)).expect("the second is answered");
        let waits = VoiceServerMsg::Waiting { sessions: vec!["h".into()] };
        assert!(frames.contains(&Outbound::Control(waits)), "{frames:?}");
    }

    #[tokio::test]
    async fn a_mark_goes_when_a_server_has_lost_the_answer() {
        let (_, marked) = connection(&Arc::default(), true).await;
        assert!(!marked, "told all the same, with none");
    }

    #[tokio::test]
    async fn what_was_talked_over_is_not_read_on_the_next_connection() {
        let conversations = Arc::new(Conversations::default());
        let mut before = start(at_work(&conversations), Prefs::default()).await;
        before.inbound.send(join("phone", None, false)).await.unwrap();
        before.signals.send(of("w", Signal::Text("One is done.".into()))).await.unwrap();
        before.quiet().await;
        before.inbound.send(Inbound::Control(VoiceClientMsg::Interrupt {})).await.unwrap();
        before.quiet().await;
        let Harness { inbound, _task: task, .. } = before;
        drop(inbound);
        task.await.unwrap();
        let mut next = start(at_work(&conversations), Prefs::default()).await;
        next.inbound.send(again("")).await.unwrap();
        next.quiet().await;
        assert!(Mock::log(&next.mock.synthesized).is_empty());
    }

    #[tokio::test]
    async fn a_stream_under_way_at_a_reconnect_loses_nothing_of_its_middle() {
        let mut h = start(at_work(&Arc::default()), Prefs::default()).await;
        h.mock.at_work.lock().unwrap().push("w".into());
        h.inbound.send(again("One is done.")).await.unwrap();
        let resumed = |f: &Outbound| matches!(f, Outbound::Control(VoiceServerMsg::Resumed { .. }));
        h.collect_until(resumed).await;
        h.signals.send(of("w", delta("i", "Three is done. "))).await.unwrap();
        h.quiet().await;
        let whole = "One is done. Two is done. Three is done.";
        h.signals.send(of("w", Signal::Text(whole.into()))).await.unwrap();
        h.quiet().await;
        assert_eq!(Mock::log(&h.mock.synthesized), ["Two is done.", "Three is done."]);
    }

    /// The one before has begun to read a reply that is still being written.
    #[tokio::test]
    async fn a_reply_handed_over_while_it_streams_is_not_said_twice() {
        let conversations = Arc::new(Conversations::default());
        let mut computer = start(at_work(&conversations), Prefs::default()).await;
        computer.inbound.send(join("computer", None, false)).await.unwrap();
        computer.quiet().await;
        let mut phone = start(at_work(&conversations), Prefs::default()).await;
        phone.inbound.send(join("phone", None, false)).await.unwrap();
        phone.quiet().await;
        phone.signals.send(of("w", delta("i", "Two is done. Three "))).await.unwrap();
        let (session, heard) = ("w".to_owned(), "One is done.".to_owned());
        let lines = vec!["Two is done.".to_owned()];
        phone.signals.send(Signal::HandedOff { session, heard, lines }).await.unwrap();
        phone.signals.send(of("w", delta("i", "is done. "))).await.unwrap();
        phone.quiet().await;
        let whole = "One is done. Two is done. Three is done.";
        phone.signals.send(of("w", Signal::Text(whole.into()))).await.unwrap();
        phone.quiet().await;
        assert_eq!(Mock::log(&phone.mock.synthesized), ["Two is done.", "Three is done."]);
    }

    #[tokio::test]
    async fn a_start_that_lost_its_connection_is_not_silenced_by_the_call_before() {
        for ended in [false, true] {
            let conversations = Arc::new(Conversations::default());
            let mut before = start(at_work(&conversations), Prefs::default()).await;
            before.inbound.send(join("before", None, false)).await.unwrap();
            let ticket = resumed(&before.quiet().await);
            if ended {
                before.inbound.send(Inbound::Control(VoiceClientMsg::End {})).await.unwrap();
                before.quiet().await;
            }
            drop(before);
            let mut now = start(at_work(&conversations), Prefs::default()).await;
            let again = VoiceClientMsg::Resume {
                conversation: "now".into(),
                utterances: 0,
                again: true,
                heard: String::new(),
                ticket: None,
                device: None,
                silent: false,
                plays: false,
            };
            now.inbound.send(Inbound::Control(again)).await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(!now.quiet().await.iter().any(is_moved), "ended: {ended}");
            now.signals.send(of("w", Signal::Text("Done.".into()))).await.unwrap();
            now.quiet().await;
            assert_eq!(Mock::log(&now.mock.synthesized), ["Done."]);
            now.inbound.send(Inbound::Control(VoiceClientMsg::End {})).await.unwrap();
            now.quiet().await;
            let mut back = start(at_work(&conversations), Prefs::default()).await;
            back.inbound.send(join("before", Some(ticket), false)).await.unwrap();
            assert!(!back.quiet().await.iter().any(is_moved), "nobody else has the voice");
        }
    }

    #[tokio::test]
    async fn an_ended_call_says_nothing_more_and_still_delivers() {
        let mut h = start(at_work(&Arc::default()), Prefs::default()).await;
        h.inbound.send(join("c", None, false)).await.unwrap();
        say_to(&h, "Deploy it.").await;
        h.inbound.send(Inbound::Control(VoiceClientMsg::End {})).await.unwrap();
        h.collect_until(is_delivered).await;
        assert_eq!(ids(&h), ["w"]);
        h.signals.send(of("w", Signal::Text("Done.".into()))).await.unwrap();
        h.quiet().await;
        assert!(Mock::log(&h.mock.synthesized).is_empty());
    }

    #[tokio::test]
    async fn a_device_hands_over_only_what_its_user_may_use() {
        let conversations = Arc::new(Conversations::default());
        let mock = Mock { barred: vec!["x".into()], ..at_work(&conversations) };
        let mut computer = start(mock, Prefs::default()).await;
        computer.inbound.send(join("computer", None, false)).await.unwrap();
        computer.quiet().await;
        conversations.speak("me", "phone", None, None, "w");
        computer.quiet().await;
        let queued = ["x", "w"].map(|id| VoiceQueued {
            id: id.into(),
            session_id: id.into(),
            text: "Later.".into(),
            urgent: false,
        });
        let unheard = VoiceClientMsg::Unheard { last: None, queued: queued.to_vec() };
        computer.inbound.send(Inbound::Control(unheard)).await.unwrap();
        computer.quiet().await;
        let parted = Mock::log(&computer.mock.parted);
        assert!(matches!(&parted[..], [Parting::Queued(q)] if q.session_id == "w"), "{parted:?}");
    }

    /// A page that sleeps never answers: its connection is cut, and the same
    /// call is not let in again.
    #[tokio::test(start_paused = true)]
    async fn a_page_that_does_not_let_go_is_cut_off() {
        let conversations = Arc::new(Conversations::default());
        let mut asleep = start(at_work(&conversations), Prefs::default()).await;
        asleep.inbound.send(join("a", None, false)).await.unwrap();
        let ticket = resumed(&asleep.quiet().await);
        conversations.hang_up("me", "a", Some("PHONE".into()));
        let told = VoiceServerMsg::Moved { device: Some("PHONE".into()), ended: true };
        assert!(asleep.quiet().await.contains(&Outbound::Control(told)));
        tokio::time::sleep(CUT * 2).await;
        assert!(asleep.inbound.is_closed(), "what its microphone hears goes nowhere");

        let mut back = start(at_work(&conversations), Prefs::default()).await;
        back.inbound.send(join("a", Some(ticket), false)).await.unwrap();
        assert!(back.quiet().await.iter().any(is_moved));
        back.inbound.send(Inbound::Control(VoiceClientMsg::End {})).await.unwrap();
        tokio::time::sleep(CUT * 2).await;
        assert!(!back.inbound.is_closed(), "one that lets go delivers its last words");
    }
}
