//! Control frames of the live voice socket (`/api/v1/ws/voice`). Audio travels
//! as binary frames in both directions: utterances up, synthesized speech down.

use serde::{Deserialize, Serialize};
#[cfg(test)]
use ts_rs::TS;

/// How long a spoken reply should be; mirrors the webui `spokenStyle` pref.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum SpokenStyle {
    #[default]
    Brief,
    Normal,
    Verbose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    Listening,
    Thinking,
    Speaking,
    /// The speech-to-text model is loading; utterances wait for it.
    Warming,
}

/// A session the user speaks with, under the short name they call it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceSession {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
}

const VOICE_MAX_CHARS: usize = 200;

/// What one session speaks with instead of its owner's settings; `null` inherits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceOverride {
    pub voice: Option<String>,
    /// Playback speed, 0.25 to 4.
    pub speed: Option<f64>,
}

impl VoiceOverride {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.voice.is_none() && self.speed.is_none()
    }

    /// Trimmed, a blank voice inheriting; an error says what is out of range.
    pub fn clean(self) -> Result<Self, &'static str> {
        let voice = self.voice.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        if voice.as_ref().is_some_and(|v| v.chars().count() > VOICE_MAX_CHARS) {
            return Err("a voice name has at most 200 characters");
        }
        if self.speed.is_some_and(|s| !(0.25..=4.0).contains(&s)) {
            return Err("a voice speed is 0.25 to 4");
        }
        Ok(Self { voice, speed: self.speed })
    }
}

/// What a session had queued to say on a device that has lost the voice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceQueued {
    pub id: String,
    pub session_id: String,
    pub text: String,
    pub urgent: bool,
}

/// A running call, wherever it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceCall {
    /// As in the `resume` of its page: two devices may have one name.
    pub conversation: String,
    pub device: Option<String>,
    pub session_id: String,
    /// Unix milliseconds.
    pub since: i64,
    /// The caller's own; else another user's with a session the caller may
    /// write to.
    pub own: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceCalls {
    pub calls: Vec<VoiceCall>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
pub struct VoiceCallEnd {
    pub conversation: String,
    /// What to call the device that ends it.
    #[serde(default)]
    pub device: Option<String>,
}

/// Said to the page itself, not to a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum VoiceCommand {
    Mute,
    Unmute,
}

/// Why talking over a reply did not stop it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(rename_all = "snake_case")]
pub enum NotStopped {
    /// The user has it switched off.
    Off,
    TooShort,
    /// Not louder than the reply's own echo.
    TooQuiet,
}

/// Browser → server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VoiceClientMsg {
    /// Barge-in: stop speaking now and, when `barge_in` is on, cut the turn.
    Interrupt {},
    /// Stop speaking the reply in progress, which the user talked over,
    /// without cutting the turn.
    Skip {},
    /// The sessions the user can call, the only ones; sent again when they
    /// change.
    Roster { sessions: Vec<VoiceSession> },
    /// Takes back the message a `hold` announced.
    Cancel {},
    /// Answers an `ask` with one of its sessions.
    Answer { session_id: String },
    /// The user picked this session by hand, of several.
    Focus { session_id: String },
    /// The next binary frame is a non-final part of the utterance; a binary
    /// frame without this marker ends it, so a bare binary is a whole utterance.
    Part {},
    /// The next binary frame is a short piece of what the microphone hears, only
    /// to tell whether it is a [`VoiceCommand`]: it is part of no utterance, and
    /// nothing of it is kept, sent on or told. Only to a server that said
    /// `commands`.
    Peek {},
    /// The next binary frame is what was said over a reply, only to tell whether
    /// it is one of the `stop_words`, or takes back what is lent. Else as `peek`;
    /// only to a server that said `stop_words`.
    StopPeek {},
    /// The user talked over a reply for a while and it went on: numbers for the
    /// server's log. Levels are thousandths of full scale.
    TalkedOver {
        reason: NotStopped,
        talked_ms: u32,
        /// The most of it that counted at a time.
        counted_ms: u32,
        needed_ms: u32,
        heard: u32,
        reply: u32,
        /// The echo's share of what is played, in thousandths, once known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        echo: Option<u32>,
    },
    /// Nothing was read aloud from the first sound of the utterance that ends
    /// with the next audio to its last: the user said it themselves. Without
    /// this it may be the echo of a reply. An app that is lent acts only on what
    /// is surely theirs.
    Quiet {
        /// What was read out in the seconds before: some speakers sound later
        /// than the page knows.
        #[serde(default)]
        after: Vec<String>,
    },
    /// The streamed utterance ended with no more audio to send.
    UtteranceEnd {},
    /// The user started talking: a message held for more speech keeps waiting.
    /// Its audio may come only once they stop.
    SpeechStart {
        /// This session has just spoken up: what follows answers it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        to: Option<String>,
    },
    /// It is quiet: this session says what it queued, a line at a time.
    SpeakUp { session_id: String, lines: Vec<String> },
    /// The session speaking up stops at once.
    Hush {},
    /// What `speech_start` announced was not speech.
    SpeechDrop {},
    /// Send what was heard now, without waiting for more speech to append.
    SendNow {},
    /// The user has heard this line of the reply.
    Played { line_id: String },
    /// Asks for a `pong`: a connection whose network is gone still looks open.
    Ping {},
    /// Sent first on each connection of a conversation: this one takes over
    /// from the previous one. The browser waits for `resumed` before it says
    /// again what it does not know to be dealt with.
    Resume {
        conversation: String,
        /// Utterances of the conversation the browser knows to be dealt with.
        utterances: u32,
        /// There was a connection before this one, perhaps to another pod.
        #[serde(default)]
        again: bool,
        /// Lines of the current reply an earlier connection already read out.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        #[cfg_attr(test, ts(optional, as = "Option<String>"))]
        heard: String,
        /// The `ticket` of the last `resumed`: without one the user has just
        /// started here, and the voice leaves their other devices.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        ticket: Option<String>,
        /// What to call this device on the others.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        device: Option<String>,
        /// Only delivers what was said before voice ended: nothing is spoken.
        #[serde(default)]
        #[cfg_attr(test, ts(optional, as = "Option<bool>"))]
        silent: bool,
        /// Each line heard is reported with `played`.
        #[serde(default)]
        #[cfg_attr(test, ts(optional, as = "Option<bool>"))]
        plays: bool,
    },
    /// The user ended the call here. The connection may stay to deliver what
    /// was said last.
    End {},
    /// Answers `moved`: the last line heard to its end, and what sessions
    /// still had to say here.
    Unheard {
        #[serde(default)]
        last: Option<String>,
        #[serde(default)]
        queued: Vec<VoiceQueued>,
    },
    /// These staged files go with the next message to this session, in place
    /// of those named before; an empty list takes them back. `attached` says
    /// when they have gone.
    Attach {
        id: String,
        session_id: String,
        /// `None` while they are being uploaded: the message waits for them.
        #[serde(default)]
        files: Option<Vec<String>>,
    },
    /// Preferences for the rest of the connection; each field keeps its
    /// previous value when absent.
    Mode {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        barge_in: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        spoken_style: Option<SpokenStyle>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voice: Option<String>,
        /// Spoken language, e.g. `fr`; empty or `auto` for the instance default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        /// An utterance that is only a [`VoiceCommand`] to mute is one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commands: Option<bool>,
        /// Said alone over a reply, one of these stops it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        stop_words: Option<Vec<String>>,
    },
}

/// Server → browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(TS), ts(export))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VoiceServerMsg {
    /// What the utterance was heard as, before it goes to the session.
    Transcript {
        text: String,
    },
    /// This server knows `peek`. Answers a `mode` that turns `commands` on.
    Commands {},
    /// What a `peek` or an utterance was, and nothing else.
    Command {
        command: VoiceCommand,
    },
    /// This server knows `stop_peek`. Answers a `mode` with `stop_words`.
    StopWords {},
    /// What a `stop_peek` was: this one of the `stop_words`, and nothing else.
    Stop {
        word: String,
    },
    State {
        state: VoiceState,
    },
    /// Binary audio frames for `line_id` follow until `speak_end`.
    SpeakStart {
        line_id: String,
        text: String,
        /// Whose words these are, when there are several sessions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The voice asked for, when the session has one of its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        voice: Option<String>,
        /// The session speaks up: how many lines of its `speak_up` are said
        /// once this one is. Its name comes first and counts for none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        up: Option<u32>,
    },
    /// A session has something to say when it is quiet: the browser keeps it
    /// until then and answers with `speak_up`.
    Queued {
        id: String,
        session_id: String,
        text: String,
        /// The user is needed.
        urgent: bool,
        /// Instead of what the session queued before.
        replaces: bool,
    },
    /// `text` goes to this session in `ms`, unless the user cancels.
    Hold {
        text: String,
        session_id: String,
        ms: u32,
    },
    /// It is not clear which of `sessions` was meant: `text` was not sent.
    Ask {
        text: String,
        sessions: Vec<String>,
    },
    /// The sessions with an answer the user has not heard, all of them.
    Waiting {
        sessions: Vec<String>,
    },
    /// `to` continues `from`, under the same short name.
    Superseded {
        from: String,
        to: String,
    },
    SpeakEnd {
        line_id: String,
    },
    Error {
        message: String,
    },
    /// The first `utterances` of this connection are dealt with. The browser
    /// sends the others again when it has to reconnect.
    Delivered {
        utterances: u32,
        /// A message went to the session; `false` when nothing was understood.
        sent: bool,
        /// It was a command: understood, with nothing to send.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[cfg_attr(test, ts(as = "Option<bool>", optional))]
        quiet: bool,
    },
    /// The files of this `attach` went with a message.
    Attached {
        id: String,
    },
    /// A message that was on its way did not reach the session, as far as
    /// anybody knows. It is not sent again; the user finds `text` in the
    /// message field of that session.
    Undelivered {
        session_id: String,
        text: String,
        /// As in `handed`, when there was one for this message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        turn_id: Option<String>,
    },
    /// A message left for this session: the server sees to it that it arrives.
    /// The stored turn carries the same `turn_id`. After a reconnect those
    /// still on their way are told again.
    Handed {
        session_id: String,
        turn_id: String,
        /// The whole message as the session gets it, with what cctui wrote
        /// around the words.
        text: String,
        /// A follow-up that is starting has it as its instruction. Only
        /// should that fail does it go to the session itself.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[cfg_attr(test, ts(as = "Option<bool>", optional))]
        instruction: bool,
    },
    /// The machine of `session_id` has the message `handed` told of.
    Received {
        session_id: String,
        turn_id: String,
    },
    Pong {},
    /// What the user says goes to this session from now on.
    Session {
        session_id: String,
        name: String,
        /// It continues the one before: what is being said goes on.
        #[serde(default)]
        follows: bool,
    },
    /// The first `utterances` of the conversation are dealt with, and the
    /// previous connection sends nothing more.
    Resumed {
        utterances: u32,
        /// Shown again by the next connection of this conversation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        ticket: Option<String>,
    },
    /// Another device of the user speaks from now on; this one is to be quiet.
    Moved {
        device: Option<String>,
        /// The user ended this call from there, and nobody speaks.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[cfg_attr(test, ts(as = "Option<bool>", optional))]
        ended: bool,
    },
    /// How often to send parts of an utterance: every `part_ms` of speech
    /// when the server transcribes live, else at the first pause after
    /// `min_part_ms` of speech. `None` keeps the browser's default. Sent
    /// when either changes from that default.
    Listen {
        part_ms: Option<u32>,
        min_part_ms: Option<u32>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_use_a_type_tag() {
        let json = serde_json::to_string(&VoiceClientMsg::Interrupt {}).unwrap();
        assert_eq!(json, r#"{"type":"interrupt"}"#);
        let skip: VoiceClientMsg = serde_json::from_str(r#"{"type":"skip"}"#).unwrap();
        assert_eq!(skip, VoiceClientMsg::Skip {});
        let mode: VoiceClientMsg =
            serde_json::from_str(r#"{"type":"mode","barge_in":false,"spoken_style":"verbose"}"#)
                .unwrap();
        assert_eq!(
            mode,
            VoiceClientMsg::Mode {
                barge_in: Some(false),
                spoken_style: Some(SpokenStyle::Verbose),
                voice: None,
                language: None,
                commands: None,
                stop_words: None,
            }
        );
        let legacy: VoiceClientMsg =
            serde_json::from_str(r#"{"type":"mode","voice":"harper","speed":1.5}"#).unwrap();
        assert_eq!(
            legacy,
            VoiceClientMsg::Mode {
                barge_in: None,
                spoken_style: None,
                voice: Some("harper".into()),
                language: None,
                commands: None,
                stop_words: None,
            }
        );
        let state =
            serde_json::to_string(&VoiceServerMsg::State { state: VoiceState::Speaking }).unwrap();
        assert_eq!(state, r#"{"type":"state","state":"speaking"}"#);
    }

    #[test]
    fn a_voice_override_is_trimmed_and_bounded() {
        let over =
            |voice: Option<&str>, speed| VoiceOverride { voice: voice.map(str::to_owned), speed };
        assert_eq!(over(Some(" harper "), Some(1.5)).clean(), Ok(over(Some("harper"), Some(1.5))));
        assert!(over(Some("  "), None).clean().unwrap().is_empty(), "blank inherits");
        for speed in [0.2, 4.5, f64::NAN] {
            assert!(over(None, Some(speed)).clean().is_err(), "{speed}");
        }
        assert!(over(Some("v".repeat(201).as_str()), None).clean().is_err());
        let partial: VoiceOverride = serde_json::from_str(r#"{"speed":2}"#).unwrap();
        assert_eq!(partial, over(None, Some(2.0)));
    }

    #[test]
    fn a_line_from_an_older_server_names_no_voice() {
        let old: VoiceServerMsg =
            serde_json::from_str(r#"{"type":"speak_start","line_id":"1-1","text":"Hi."}"#).unwrap();
        let line = VoiceServerMsg::SpeakStart {
            line_id: "1-1".into(),
            text: "Hi.".into(),
            session_id: None,
            voice: None,
            up: None,
        };
        assert_eq!(old, line);
        let json = serde_json::to_string(&line).unwrap();
        assert_eq!(json, r#"{"type":"speak_start","line_id":"1-1","text":"Hi."}"#);
    }

    #[test]
    fn utterance_part_markers_are_bare_tags() {
        let part = serde_json::to_string(&VoiceClientMsg::Part {}).unwrap();
        assert_eq!(part, r#"{"type":"part"}"#);
        let peek: VoiceClientMsg = serde_json::from_str(r#"{"type":"peek"}"#).unwrap();
        assert_eq!(peek, VoiceClientMsg::Peek {});
        let command = VoiceServerMsg::Command { command: VoiceCommand::Unmute };
        let command = serde_json::to_string(&command).unwrap();
        assert_eq!(command, r#"{"type":"command","command":"unmute"}"#);
        let stop: VoiceClientMsg = serde_json::from_str(r#"{"type":"stop_peek"}"#).unwrap();
        assert_eq!(stop, VoiceClientMsg::StopPeek {});
        let stop = serde_json::to_string(&VoiceServerMsg::Stop { word: "attends".into() }).unwrap();
        assert_eq!(stop, r#"{"type":"stop","word":"attends"}"#);
        let end: VoiceClientMsg = serde_json::from_str(r#"{"type":"utterance_end"}"#).unwrap();
        assert_eq!(end, VoiceClientMsg::UtteranceEnd {});
        let now = serde_json::to_string(&VoiceClientMsg::SendNow {}).unwrap();
        assert_eq!(now, r#"{"type":"send_now"}"#);
        let start: VoiceClientMsg = serde_json::from_str(r#"{"type":"speech_start"}"#).unwrap();
        assert_eq!(start, VoiceClientMsg::SpeechStart { to: None });
        let drop: VoiceClientMsg = serde_json::from_str(r#"{"type":"speech_drop"}"#).unwrap();
        assert_eq!(drop, VoiceClientMsg::SpeechDrop {});
        let asked: VoiceClientMsg = serde_json::from_str(r#"{"type":"ping"}"#).unwrap();
        assert_eq!(asked, VoiceClientMsg::Ping {});
        let played: VoiceClientMsg =
            serde_json::from_str(r#"{"type":"played","line_id":"1-2"}"#).unwrap();
        assert_eq!(played, VoiceClientMsg::Played { line_id: "1-2".into() });
        let answer = serde_json::to_string(&VoiceServerMsg::Pong {}).unwrap();
        assert_eq!(answer, r#"{"type":"pong"}"#);
        let takeover = r#"{"type":"resume","conversation":"c","utterances":2}"#;
        let resume: VoiceClientMsg = serde_json::from_str(takeover).unwrap();
        assert_eq!(
            resume,
            VoiceClientMsg::Resume {
                conversation: "c".into(),
                utterances: 2,
                again: false,
                heard: String::new(),
                ticket: None,
                device: None,
                silent: false,
                plays: false,
            }
        );
        let dealt = serde_json::to_string(&VoiceServerMsg::Resumed { utterances: 3, ticket: None })
            .unwrap();
        assert_eq!(dealt, r#"{"type":"resumed","utterances":3}"#);
        let delivered = serde_json::to_string(&VoiceServerMsg::Delivered {
            utterances: 2,
            sent: true,
            quiet: false,
        })
        .unwrap();
        assert_eq!(delivered, r#"{"type":"delivered","utterances":2,"sent":true}"#);
        let old = r#"{"type":"undelivered","session_id":"s","text":"Hi."}"#;
        let lost = VoiceServerMsg::Undelivered {
            session_id: "s".into(),
            text: "Hi.".into(),
            turn_id: None,
        };
        assert_eq!(serde_json::to_string(&lost).unwrap(), old);
        assert_eq!(serde_json::from_str::<VoiceServerMsg>(old).unwrap(), lost);
        let handed = |instruction| VoiceServerMsg::Handed {
            session_id: "s".into(),
            turn_id: "t".into(),
            text: "Hi.".into(),
            instruction,
        };
        let plain = r#"{"type":"handed","session_id":"s","turn_id":"t","text":"Hi."}"#;
        assert_eq!(serde_json::to_string(&handed(false)).unwrap(), plain);
        let taken = serde_json::to_string(&handed(true)).unwrap();
        assert!(taken.ends_with(r#""instruction":true}"#), "{taken}");
        let listen = VoiceServerMsg::Listen { part_ms: Some(320), min_part_ms: None };
        let listen = serde_json::to_string(&listen).unwrap();
        assert_eq!(listen, r#"{"type":"listen","part_ms":320,"min_part_ms":null}"#);
        let batch = VoiceServerMsg::Listen { part_ms: None, min_part_ms: Some(2000) };
        let batch = serde_json::to_string(&batch).unwrap();
        assert_eq!(batch, r#"{"type":"listen","part_ms":null,"min_part_ms":2000}"#);
        let old: VoiceServerMsg =
            serde_json::from_str(r#"{"type":"listen","part_ms":320}"#).unwrap();
        assert_eq!(old, VoiceServerMsg::Listen { part_ms: Some(320), min_part_ms: None });
    }
}
