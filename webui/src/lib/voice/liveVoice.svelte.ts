/** The live voice loop for one session: microphone + VAD in, utterances up
 *  the voice socket, transcript and spoken reply back. The socket, VAD and
 *  player are injectable so the state machine runs under test. */
import type { VoiceClientMsg } from '@bindings/VoiceClientMsg';
import type { VoiceCommand } from '@bindings/VoiceCommand';
import type { VoiceServerMsg } from '@bindings/VoiceServerMsg';
import { wsBase } from '#lib/config.ts';
import { m } from '#lib/paraglide/messages.js';
import type { VoiceSettings } from '#lib/settings.svelte.ts';
import type { TalkEvent } from './voiceTalk.svelte.ts';
import { CHUNKER_DEFAULTS, type ChunkerOptions, UtteranceChunker } from './chunker';
import { EchoGuard } from './echoGuard';
import type { MuteWords } from './muteWords';
import { OwnSound } from './ownSound';
import { floatToPcm16, frameLevel, rms } from './pcm';
import type { SpeechPlayer } from './player';
import { ReplyGate } from './replyGate';
import { ShortSpeech } from './shortSpeech';
import { CUE_MS, SpeakUp, type Turn } from './speakUp';
import { says } from './stopWords';
import { TalkedOver } from './talkedOver';
import { sessionPitch, TONE_HZ, type VoiceTone } from './tones';
import type { VadFactory, VadHandle } from './vad';
import { Hiss, RoomLevel, TRAIL_MAX_MS, WHISPER_DETECTION, WHISPER_PRE_ROLL_MS } from './whisper';

/** How long a transcribed turn may sit between the server's `listening` and
 *  its first sentence before the loop gives up on a reply. */
export const REPLY_GRACE_MS = 4000;

/** Speech this soon after playback stops may be the speakers' echo tail. */
export const ECHO_TAIL_MS = 600;

/** How long the end of a reply still rings in the microphone. */
export const ECHO_DECAY_MS = 400;

/** A line stopped after this long was heard well enough to be answered: the
 *  user began to talk `bargeInMs` before it stopped. */
export const cutHeardMs = (bargeInMs: number) => bargeInMs + 400;
/** A longer one needs most of it: a character takes about 70 ms to say. */
export const CUT_HEARD_MS_PER_CHAR = 50;
/** Over a reply, speech barges in once `bargeInMs` of it are this sure, and not
 *  the reply's own echo. */
export const BARGE_IN_PROB = 0.8;
/** The same over a session that only speaks up: it can do so again. */
export const SPEAK_UP_STOP_MS = 300;
const BARGE_IN_RESET_PROB = 0.3;
/** A gap inside a sentence: what was said before it still counts. */
const BARGE_IN_GAP_MS = 400;
/** What a moment that may be either takes off that. */
const UNCLEAR = 0.25;
/** Kept from before a barge-in: its first syllable, no more of the reply. */
const BARGE_IN_LEAD_MS = 200;

/** A reopened microphone that has not answered by then is not available yet:
 *  with the screen off, Chromium neither opens nor refuses it. */
export const MIC_WAIT_MS = 3000;

/** How long a sound of ours, played now, may be heard by the microphone. */
export const TONE_MS = 1200;
/** Speech that starts then is the user's once this many frames hold more than
 *  our sound. */
const SOMEONE_FRAMES = 4;
/** How long the microphone opened again waits for the old one to close: the
 *  phone keeps its audio mode while any is open. */
const MIC_CLOSE_MS = 1000;
/** Between two attempts to open a microphone that was open before in the call. */
export const MIC_RETRY_MS = 5000;
/** A pause this long ends what is said by the page: speech after it is the user's. */
const WORD_PAUSE_MS = 150;
/** The room as it was in the last second nobody talked: louder than this share
 *  of its frames. */
const ROOM_FRAMES = 31;
const ROOM_SHARE = 0.8;

/** What makes speech after a reply the user's, as the detector would say had
 *  the echo not already opened it. */
const SPEECH_AFTER_REPLY = { positiveSpeechThreshold: 0.3, minSpeechMs: 400 };

export type LiveStatus =
	| 'off'
	| 'connecting'
	| 'warming'
	| 'listening'
	| 'thinking'
	| 'speaking'
	| 'reconnecting'
	| 'error';

/** What a reopened microphone that does not hear yet is doing. */
export type MicWait = 'opening' | 'unavailable';

/** The spoken language for speech-to-text; `auto` keeps the instance default. */
export type SpokenLanguage = 'auto' | 'en' | 'fr';
export const SPOKEN_LANGUAGES: readonly SpokenLanguage[] = ['auto', 'en', 'fr'];

/** After `finish`, how long the socket waits for a transcript, and how long
 *  after one for the server to hand the message to the session: it drops both
 *  when the socket closes. */
export const TRANSCRIPT_WAIT_MS = 20_000;
export const DELIVERY_WAIT_MS = 5_000;
/** How long the server has a message wait for files still being uploaded. */
const ATTACH_WAIT_MS = 15_000;

/** How long after voice ended without a connection its last words are tried. */
export const HAND_OVER_MS = 2 * 60_000;
/** The server counts a call it did not hear the end of as going on for this
 *  long, and keeps the user's other devices quiet. */
const REMEMBERED_MS = 15 * 60_000;

/** Waits between attempts to get a lost connection back; the last repeats. */
export const RETRY_MS: readonly number[] = [300, 1000, 2000, 4000, 8000, 15_000];
/** An attempt that neither opens nor fails is given up after this long. */
export const ATTEMPT_MS = 10_000;
/** The server is asked for a sign of life after this long without a frame. */
const QUIET_MS = 4000;
/** Without one this long after asking, the connection is dead though it looks
 *  open: a phone that lost its network never closes it. */
const PONG_MS = 6000;
/** The same when there is reason for doubt: the network or the page is back. */
const DOUBT_MS = 3000;
const PING_GAP_MS = 1000;
const CHECK_MS = 1000;
/** The slowest upload to wait for: a ping queues behind the audio. */
const UPLOAD_BYTES_PER_MS = 64;

/** Live voice ends once the connection has been gone this long. */
export const GIVE_UP_MS = 10 * 60_000;
/** Speech kept while there is no connection: five minutes of it. */
const BACKLOG_BYTES = 5 * 60 * 16_000 * 2;
/** Said by a session, these must not mute or unmute. */
const NAMES_COMMAND = /mute|muet|micro|ミュート|\bi(['’]| a)?m back\b/i;
/** How long after such a line its echo may still be taken for the user. */
const COMMAND_ECHO_MS = 1000;
const COMMAND_SPEECH_PROB = 0.5;
/** The user went on after what may have been a command: it was none. */
const WENT_ON_MS = 150;
/** The pause that ends a stop word: it is to work at once. */
const STOP_PAUSE_MS = 300;
/** A sentence read this long ago may still be what was heard. */
const STOP_ECHO_MS = 3000;

/** How the server closes a socket whose sign-in was revoked. */
const SIGNED_OUT_CODE = 1008;
/** What carries speech, so what a lost connection must not lose. */
const SPEECH_MSGS: ReadonlySet<string> = new Set([
	'part',
	'quiet',
	'utterance_end',
	'speech_start',
	'speech_drop',
	'send_now'
]);

interface Utterance {
	messages: (string | ArrayBuffer)[];
	bytes: number;
	over: boolean;
	/** The user has the words back. */
	returned?: boolean;
	/** It may have been a noise: nothing is shown until words come of it. */
	unsure?: boolean;
}

const inWriting = (said: readonly Utterance[]) => said.some((u) => u.over && !u.returned && !u.unsure);

interface Ping {
	/** When the wait for a sign of life started. */
	at: number;
	waitMs: number;
	/** Audio bytes sent before it. */
	sent: number;
}

interface Retry {
	since: number;
	tries: number;
	at: number;
	timer: ReturnType<typeof setTimeout>;
}

const TALKING: ReadonlySet<LiveStatus> = new Set(['listening', 'thinking', 'speaking']);

export interface SocketLike {
	binaryType: BinaryType;
	readyState: number;
	readonly bufferedAmount?: number;
	onopen: ((ev: Event) => void) | null;
	onclose: ((ev: CloseEvent) => void) | null;
	onerror: ((ev: Event) => void) | null;
	onmessage: ((ev: MessageEvent) => void) | null;
	send(data: string | ArrayBuffer): void;
	close(): void;
}

export interface LiveVoiceDeps {
	connect: (url: string) => SocketLike;
	/** False: what was said waits, nothing is sent. */
	signedIn?: () => boolean;
	vad: VadFactory;
	player: SpeechPlayer;
	/** Of the line being played. */
	speed?: () => number;
	wakeLock: () => Promise<() => void>;
	prefs: () => VoiceSettings;
	/** The voice of a session that has its own. */
	voiceOf?: (sessionId: string) => string | undefined;
	/** The page plays something else aloud (a voice note, a message read out),
	 *  or dictates elsewhere: what the microphone hears is not for this. */
	playingElsewhere?: () => boolean;
	/** When the page last played something else aloud, also while muted. */
	elsewhereUntil?: () => number;
	tones?: { unlock(): void; play(tone: VoiceTone, quiet?: boolean, pitch?: number): void; release(): void };
	/** "Muted" and "Unmuted", said aloud. */
	words?: Pick<MuteWords, 'prepare' | 'say' | 'stop' | 'playing' | 'level' | 'spot'>;
	/** What the bubbles show. */
	talk?: (event: TalkEvent) => void;
	/** The speech model writes nothing for a noise, so one may be sent to it. */
	silentOnNoise?: () => boolean;
	/** The user wants no news at this hour. */
	quietHours?: () => boolean;
	/** What this device is called on the user's others. */
	device?: () => string;
	/** Another device has the voice now, or has `ended` this call; this one is quiet. */
	left?: (device: string | null, ended: boolean) => void;
	/** Voice is over, and its last words did not reach the session. */
	notSent?: () => void;
	/** A message that had left did not reach the session. */
	undelivered?: (sessionId: string, text: string, turn?: string) => void;
	/** A message left for a session; `turn` is the one it starts there. */
	handed?: (message: Extract<VoiceServerMsg, { type: 'handed' }>) => void;
	received?: (sessionId: string, turn: string) => void;
	/** What was said to this session in `call` is being written down; `null`
	 *  once nothing is. */
	writing?: (call: string, sessionId: string | null) => void;
	/** The call ended before these sessions could say what they had to. */
	unheard?: (sessions: string[]) => void;
	/** The files of this `attach` went with a message. */
	attached?: (id: string) => void;
	/** The user named another session: they speak with it from now on. */
	moved?: (sessionId: string, name: string) => void;
	chunker?: Partial<ChunkerOptions>;
}

export function voiceSocketUrl(sessionId: string, language: SpokenLanguage = 'auto', multi = false): string {
	const lang = language === 'auto' ? '' : `&language=${language}`;
	return `${wsBase()}/ws/voice?session=${encodeURIComponent(sessionId)}${lang}${multi ? '&multi=true' : ''}`;
}

function parse(data: unknown): VoiceServerMsg | null {
	if (typeof data !== 'string') return null;
	try {
		return JSON.parse(data);
	} catch {
		return null;
	}
}

/** `randomUUID` exists only on a secure origin. */
export function randomId(): string {
	return crypto.randomUUID?.() ?? `${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

interface SpokenLine {
	session: string;
	text: string;
	/** Set when the session has a voice of its own. */
	voice?: string;
	/** Of a session that speaks up: its lines said once this one is. */
	up?: number;
}

/** Speech has an RMS of about a quarter of full scale at most. */
const LOUDNESS_GAIN = 4;
/** Drawn for a line whose level the player cannot read. */
const LOUDNESS_UNREAD = 0.35;

export class LiveVoice {
	status = $state<LiveStatus>('off');
	level = $state(0);
	muted = $state(false);
	/** Muted by voice: the microphone is open, only to hear "unmute". Short pieces
	 *  of speech go to the server for that, and nothing comes of any other. */
	asleep = $state(false);
	/** Null once the microphone is open, and while muted. */
	mic = $state<MicWait | null>(null);
	transcript = $state('');
	/** The sentence that sounds right now, not the one that just arrived. */
	sounding = $state.raw<SpokenLine | null>(null);
	error = $state<string | null>(null);
	language = $state<SpokenLanguage>('auto');
	/** An utterance is being recorded: `sendNow` has something to send. */
	hearing = $state(false);
	/** Whether other sessions of the call may speak up while it is quiet. */
	othersSpeak = $state(true);
	/** Listening on the whisper settings. */
	whisper = $state(false);

	private readonly up = new SpeakUp();
	private cue: ReturnType<typeof setTimeout> | null = null;
	/** Lines of the session that speaks up, on their way or sounding. */
	private readonly upLines = new Set<string>();
	/** Its lines heard once the sounding one ends. */
	private upSaid: number | null = null;
	/** The line that sounds, and the last one heard to its end. */
	private playingLine: string | null = null;
	private heardLine: string | null = null;
	/** When it began to sound, and over which connection it came. */
	private playingSince = 0;
	private playingChars = 0;
	private playingFrom: SocketLike | null = null;
	/** What sounds is being stopped, not over. */
	private cutting = false;
	/** Shown to the server when this conversation connects again. */
	private ticket: string | null = null;
	/** The session moved to by hand, which then says at once what it has. */
	private picked: string | null = null;
	/** Utterances said before that and not dealt with yet: they are not for it. */
	private pickedAfter = 0;
	/** The reply was cut while no connection could tell the server. */
	private owedCut: 'interrupt' | 'skip' | null = null;
	/** The server asked whom a message is for, and lets go of it once it has
	 *  dealt with an answer. */
	private question: 'open' | 'answered' | null = null;
	/** The server was told that the call is over, or is about to be. */
	private ended = false;
	private lastSentAt = 0;
	private sessionId = '';
	/** The user may name other sessions to speak with. */
	private multi = $state(false);
	/** Sentences on their way to the player, by line. */
	private readonly lines = new Map<string, SpokenLine>();
	/** Line ids start over with each connection. */
	private readonly cameOver = new WeakMap<SpokenLine, SocketLike>();
	/** What the server was last told to speak with. */
	private toldVoice = '';
	private toldRoster = '';
	/** Files that wait for the next message, by session. */
	private staged = new Map<string, Extract<VoiceClientMsg, { type: 'attach' }>>();
	/** The sessions that continue others, by the one they continue. */
	private heirs = new Map<string, string>();
	/** Delivers the last words of a call that is over. */
	private closing: SocketLike | null = null;
	/** Goes up when the person signs out. */
	private forgotten = 0;
	/** The microphone is to be opened anew, once nothing is in the way. */
	private staleMic = false;
	private opened = false;
	private retry: Retry | null = null;
	private attemptAt = 0;
	/** What was said, an utterance each, until the server says it is delivered. */
	private undelivered: Utterance[] = [];
	/** The start of speech that answers another session, until audio of it is
	 *  kept: without it the server would take it for the one the talk is with. */
	private opening: string | null = null;
	/** Whom the words being written down are for, when not the session the talk
	 *  is with. */
	private addressee: string | null = null;
	private toldWriting: string | null = null;
	/** Utterances this connection has already delivered. */
	private delivered = 0;
	/** Names this conversation to the server across its connections. */
	private conversation = '';
	/** Utterances of the conversation that are not to be said again. */
	private dealt = 0;
	/** The server answers pings and hands over between connections. */
	private answers = false;
	/** Lines of the current reply received so far: the next connection must not
	 *  read them again. */
	private heard: string[] = [];
	private line: { id: string; text: string } | null = null;
	/** Reconnected, and the server has yet to say what it had dealt with. */
	private resuming = false;
	private heardAt = 0;
	private ping: Ping | null = null;
	private pingedAt = 0;
	/** Audio bytes sent on this connection, and those known to have arrived. */
	private sentBytes = 0;
	private ackedBytes = 0;
	private buffered = 0;
	/** The user has heard that the message being delivered did not go out. */
	private toldUnsent = false;
	/** A reply was playing when they should have. */
	private owesUnsent = false;
	private tonedAt = 0;
	private toned: VoiceTone[] = [];
	private tonedPitch = 1;
	private readonly ownSounds = new Map<string, OwnSound>();
	/** Frames since that sound began that hold more than it. */
	private someone = 0;
	/** Speech that started over it, and may be only that: recorded, unannounced. */
	private suspect = false;
	/** When the page last said that the microphone is off or on. */
	private wordedAt = 0;
	/** Speech that began meanwhile, and may be only that: kept until it is more. */
	private held = false;
	private heldFrames = 0;
	private heldPause = 0;
	/** Levels of the last frames before it, but for speech. */
	private before: number[] = [];
	private readonly short: ShortSpeech;
	/** The server tells commands from speech. */
	private commands = false;
	/** It also knows stop words. */
	private stops = false;
	/** What is said over a reply, cut into pieces: one may be a stop word. */
	private readonly overPiece: ShortSpeech;
	/** Such a piece is being said: it is asked about though the reply has ended. */
	private overPieceOpen = false;
	/** Speech since the last one asked about, in samples. */
	private overWentOn = 0;
	/** The utterance being heard is that piece, and stopped the reply. */
	private overPieceHeard = false;
	/** The sentences read last, each with when it ended. */
	private readLast: { text: string; until: number }[] = [];
	/** What is said over the reply that sounds, while it goes on. */
	private talked: TalkedOver | null = null;
	/** Nothing of the utterance being heard came before the piece being spoken. */
	private first = false;
	/** What was read just before the utterance; null once it may hold the echo of
	 *  something read aloud: an app that is lent must not take that for the user. */
	private readBefore: string[] | null = null;
	/** Speech since the last piece that may be a command, in samples. */
	private wentOn = 0;
	private commandNamedAt = 0;
	/** The detector hears speech, whether or not it is listened to. */
	private inSpeech = false;
	/** That speech began while muted: what is said from now on counts. */
	private rejoin = false;
	private clock: ReturnType<typeof setInterval> | null = null;
	/** Something else has the microphone, or plays aloud: nothing is heard. */
	paused = $state(false);
	/** Bumped each time the microphone is opened: callbacks of an older one are stale. */
	private micRun = 0;
	private endMicWait: (() => void) | null = null;
	/** Since when the detector has been opening the microphone; 0 if it was
	 *  refused, after which the detector never opens it again. */
	private micAskedAt: number | null = null;
	/** The microphone was open in this call: that it cannot be now ends nothing. */
	private hadMic = false;
	/** It could not be opened again, and is tried from then on; null while it can. */
	private micRetryAt: number | null = null;
	/** The user was not told yet that the microphone is on, or cannot be. */
	private owesOn = false;
	private owesOff = false;
	/** Bumped by each start and end. */
	private run = 0;
	private socket: SocketLike | null = null;
	private vad: VadHandle | null = null;
	private releaseWakeLock: (() => void) | null = null;
	/** Lowest reply generation the server can still send after our interrupts;
	 *  older lines are leftovers of a cut reply. */
	private minGen = 1;
	private lineGen = 0;
	private server: LiveStatus = 'off';
	private playing = false;
	private awaitingReply = false;
	private quietAt = 0;
	/** The speech in progress started over a reply and is being ignored. */
	private echo = false;
	/** Speech over a reply, in samples, that may still turn out to be its echo. */
	private barging: number | null = null;
	/** Samples of a gap in that speech. */
	private bargeGap = 0;
	/** Samples since anything in it was not the echo. */
	private echoRun = 0;
	/** Samples since that speech last began, silence included. */
	private bargeRun = 0;
	private guard: EchoGuard | null = null;
	/** A reply was heard, or still rang, in the last frame. */
	private rang = false;
	/** Speech samples since the reply died away, while speech that began
	 *  over it is still open; null until then. */
	private late: number | null = null;
	private room: RoomLevel | null = null;
	/** Samples since the detector ended an utterance that goes on by level. */
	private trail: number | null = null;
	/** The detector started again within such an utterance. */
	private resumed = false;
	private hiss: Hiss | null = null;
	/** Samples of an utterance that began by level, until the detector hears it
	 *  too; without it, it also ends by level. */
	private faint: number | null = null;
	/** An utterance that began by level may be a noise of the room: it is recorded
	 *  and sent, but nothing waits for it until it is likely someone. */
	private unsure = false;
	private unsureFor = 0;
	/** The utterance is loud enough over the room to be one, whatever the detector says. */
	private audible = false;
	private readonly sampleRate: number;
	private replyTimer: ReturnType<typeof setTimeout> | null = null;
	private readonly deps: LiveVoiceDeps;

	/** How loud whoever is heard is at this moment, 0 to 1: the reply while one is
	 *  played, else the user. To be polled; it announces no change. */
	get loudness(): number {
		const { player } = this.deps;
		if (!player.playing) return this.level;
		return player.level === 1 ? LOUDNESS_UNREAD : Math.min(1, player.level * LOUDNESS_GAIN);
	}
	private readonly chunker: UtteranceChunker;
	private readonly gate: ReplyGate;

	constructor(deps: LiveVoiceDeps) {
		this.deps = deps;
		this.sampleRate = deps.chunker?.sampleRate ?? CHUNKER_DEFAULTS.sampleRate;
		this.short = new ShortSpeech(this.sampleRate);
		this.overPiece = new ShortSpeech(this.sampleRate, STOP_PAUSE_MS);
		this.chunker = new UtteranceChunker((s, last) => this.sendPart(s, last), deps.chunker);
		this.gate = new ReplyGate({
			delayMs: () => deps.prefs().replyDelayMs,
			onChange: () => {
				this.holdReply();
				if (this.socket) this.show();
			}
		});
		deps.player.onLine?.((id) => {
			const line = this.lines.get(id);
			this.lines.delete(id);
			this.lineOver();
			this.playingLine = id;
			this.playingSince = Date.now();
			this.playingChars = line?.text.length ?? 0;
			this.playingFrom = (line && this.cameOver.get(line)) ?? null;
			this.upHeard();
			this.upSaid = line?.up ?? null;
			this.wasRead();
			this.sounding = line ?? null;
			if (line) deps.talk?.({ type: 'speaks', session: line.session, text: line.text });
		});
		deps.player.onIdleChange((idle) => {
			if (idle) {
				this.lineOver();
				this.upHeard();
				this.wasRead();
				this.reportTalk();
				this.sounding = null;
				deps.talk?.({ type: 'silent' });
			}
			this.playing = !idle;
			if (idle) {
				this.quietAt = Date.now();
				this.gate.drained();
				if (this.owesUnsent && !this.deps.player.playing) this.tell('unsent');
			}
			if (this.socket) this.show();
		});
	}

	get several(): boolean {
		return this.active && this.multi;
	}

	get active(): boolean {
		return this.status !== 'off' && this.status !== 'error';
	}

	/** The call held here, or held last. */
	get call(): string {
		return this.conversation;
	}

	/** Must run from a user gesture: it unlocks audio for iOS. */
	async start(sessionId: string) {
		if (this.socket) return;
		this.sessionId = sessionId;
		this.multi = this.deps.prefs().sessions.length > 1;
		this.lines.clear();
		this.othersSpeak = true;
		this.opened = false;
		this.ended = false;
		this.conversation = randomId();
		this.staged = new Map();
		this.heirs.clear();
		this.dealt = 0;
		this.ticket = null;
		this.heard = [];
		this.answers = false;
		this.error = null;
		this.transcript = '';
		this.server = 'connecting';
		this.status = 'connecting';
		this.owedCut = null;
		this.language = this.deps.prefs().language;
		this.whisper = this.deps.prefs().mode === 'whisper';
		this.chunker.setWhole(this.whisper);
		this.chunker.setPreRollMs(null);
		void this.deps.player.unlock();
		this.deps.tones?.unlock();
		this.toldUnsent = false;
		this.owesUnsent = false;
		const run = ++this.run;
		this.open();
		this.syncWords();
		this.clock = setInterval(() => {
			this.reconnect();
			this.letSpeakUp();
			if (!this.muted && this.micRetryAt !== null && Date.now() >= this.micRetryAt) this.renewMic();
		}, CHECK_MS);
		const release = await this.deps.wakeLock();
		if (this.run === run) this.releaseWakeLock = release;
		else release();
	}

	private open() {
		const sock = this.deps.connect(voiceSocketUrl(this.sessionId, this.language, this.multi));
		sock.binaryType = 'arraybuffer';
		this.line = null;
		this.heardLine = null;
		this.minGen = 1;
		this.lineGen = 0;
		this.socket = sock;
		this.attemptAt = Date.now();
		this.resuming = false;
		this.ping = null;
		this.pingedAt = 0;
		this.sentBytes = 0;
		this.ackedBytes = 0;
		this.buffered = 0;
		this.commands = false;
		this.stops = false;
		sock.onopen = () => {
			if (this.socket !== sock) return;
			this.heardAt = Date.now();
			this.sendMode();
			this.sendRoster();
			for (const msg of this.staged.values()) this.send(msg);
			this.send({
				type: 'resume',
				conversation: this.conversation,
				utterances: this.dealt,
				again: this.opened,
				plays: true,
				...(this.heard.length && { heard: this.heard.join('\n') }),
				...(this.ticket && { ticket: this.ticket }),
				...(this.deps.device && { device: this.deps.device() })
			});
			if (this.opened && this.answers) this.resuming = true;
			else if (this.opened) this.reopened(sock);
			else {
				this.opened = true;
				void this.startMic();
			}
		};
		sock.onmessage = (ev) => {
			if (this.socket !== sock) return;
			this.heardAt = Date.now();
			this.onMessage(ev.data);
		};
		sock.onerror = () => {
			if (this.socket === sock && !this.opened) this.fail('voice socket error');
		};
		sock.onclose = (ev) => {
			if (this.socket !== sock) return;
			if (this.opened && ev.code !== SIGNED_OUT_CODE) this.lost();
			else this.stop();
		};
	}

	/** The connection dropped: the microphone, and a reply already received, go
	 *  on while it is brought back. */
	private lost() {
		this.resuming = false;
		this.hushUp();
		const since = this.retry?.since ?? Date.now();
		if (Date.now() - since >= GIVE_UP_MS) return this.fail(m.voice_live_lost());
		const tries = this.retry?.tries ?? 0;
		if (this.retry) clearTimeout(this.retry.timer);
		const wait = RETRY_MS[Math.min(tries, RETRY_MS.length - 1)];
		const timer = setTimeout(() => this.reconnect(), wait);
		this.retry = { since, tries: tries + 1, at: Date.now() + wait, timer };
		this.endAwait();
		this.setServer('reconnecting');
	}

	/** Tries a lost connection again, and checks one that looks open. `now` is
	 *  for a network or page that came back. The browser throttles timers with
	 *  the screen off, so the caller's own events drive it too. */
	reconnect(now = false) {
		if (this.sleptThrough()) return this.fail(m.voice_live_lost());
		if (!this.retry) return this.check(now);
		const sock = this.socket;
		if (sock && (sock.readyState === 0 || this.resuming)) {
			if (Date.now() - this.attemptAt < (now ? DOUBT_MS : ATTEMPT_MS)) return;
			this.drop(sock);
			if (now) this.open();
			else this.lost();
			return;
		}
		if (now || Date.now() >= this.retry.at) this.open();
	}

	/** The page slept for so long that nobody expects its microphone, not muted,
	 *  to go on. */
	private sleptThrough(): boolean {
		return !this.muted && !!this.socket && this.opened && this.answers && Date.now() - this.heardAt >= GIVE_UP_MS;
	}

	/** Any frame, or audio leaving the browser, is a sign of life. */
	private check(doubt: boolean) {
		const sock = this.socket;
		if (!sock || sock.readyState !== 1 || !this.answers) return;
		const now = Date.now();
		const buffered = sock.bufferedAmount ?? 0;
		const alive = buffered < this.buffered ? now : this.heardAt;
		this.buffered = buffered;
		const unheard = this.sentBytes - this.ackedBytes;
		if (this.ping) {
			this.ping.at = Math.max(this.ping.at, alive);
			const late = now - this.ping.at - this.ping.waitMs - unheard / UPLOAD_BYTES_PER_MS;
			if (late >= 0 && !doubt) {
				this.drop(sock);
				this.lost();
				return;
			}
			if (late < 0) {
				if (doubt) this.ping.waitMs = Math.min(this.ping.waitMs, now - this.ping.at + DOUBT_MS);
				return;
			}
		} else if (!doubt && (now - this.pingedAt < PING_GAP_MS || (!unheard && now - alive < QUIET_MS))) return;
		this.pingedAt = now;
		this.ping = { at: now, waitMs: doubt ? DOUBT_MS : PONG_MS, sent: this.sentBytes };
		this.send({ type: 'ping' });
	}

	/** The server says how much of the conversation it has dealt with: on a new
	 *  connection, the rest is said again. */
	private handedOver(utterances: number) {
		this.answers = true;
		const news = utterances - this.dealt;
		if (news > 0) {
			if (this.question !== 'open') this.tell('sent');
			if (this.question === 'answered') this.closeQuestion();
			this.dealtOff(news);
			this.dealt = utterances;
			this.tellWriting();
		}
		if (this.resuming && this.socket) this.reopened(this.socket);
	}

	private reopened(sock: SocketLike) {
		if (this.retry) clearTimeout(this.retry.timer);
		this.retry = null;
		this.resuming = false;
		this.delivered = 0;
		if (this.micRetryAt !== null) this.micRetryAt = 0;
		this.loseQuestion();
		if (this.owedCut) {
			this.send({ type: this.owedCut });
			this.owedCut = null;
			this.minGen = 2;
		}
		const { picked, pickedAfter } = this;
		const pick = () => picked && picked !== this.sessionId && this.send({ type: 'focus', session_id: picked });
		this.undelivered.forEach((u, i) => {
			if (i === pickedAfter) pick();
			for (const data of u.messages) this.push(sock, data);
		});
		if (pickedAfter >= this.undelivered.length) pick();
		if (this.opening) this.push(sock, this.opening);
		if (this.undelivered.length) this.lastSentAt = Date.now();
		// A server from before commands cannot hear "unmute".
		if (this.asleep && !this.commands) this.setMuted(true);
		this.setServer('listening');
	}

	private drop(sock: SocketLike) {
		sock.onopen = null;
		sock.onmessage = null;
		sock.onerror = null;
		sock.onclose = null;
		sock.close();
	}

	stop() {
		this.teardown();
		this.status = 'off';
	}

	/** Stops listening, but what was said still reaches the session. */
	finish() {
		this.sendNow();
		const sock = this.socket;
		const open = sock?.readyState === 1;
		const inFlight = Date.now() - this.lastSentAt < TRANSCRIPT_WAIT_MS;
		const answered = this.undelivered.length || this.question === 'answered';
		if (this.question && (!open || this.resuming || !answered)) {
			this.loseQuestion();
			this.undelivered = [];
		}
		this.question = null;
		if (this.undelivered.length || (open && inFlight)) {
			this.send({ type: 'end' });
			this.ended = true;
			this.handOver(open ? sock : null);
			// The hand-over keeps an open one, and closes it.
			if (open) this.socket = null;
		}
		this.stop();
	}

	private lineOver() {
		const id = this.playingLine;
		if (id) this.heardLine = id;
		this.playingLine = null;
		if (!id || !this.multi || !this.playingFrom || this.playingFrom !== this.socket) return;
		const least = cutHeardMs(this.deps.prefs().bargeInMs);
		const enough = Math.max(least, (this.playingChars * CUT_HEARD_MS_PER_CHAR) / (this.deps.speed?.() ?? 1));
		const heard = !this.cutting || Date.now() - this.playingSince >= enough;
		if (heard) this.send({ type: 'played', line_id: id });
	}

	private cutOff() {
		this.cutting = true;
		this.deps.player.stop();
		this.cutting = false;
	}

	/** Another device of the user speaks from now on: it gets what was not
	 *  heard here, and only what was said here is still delivered. */
	private giveWay(device: string | null, ended = false) {
		const last = this.heardLine;
		const queued = this.up.leave().map(({ session, ...rest }) => ({ ...rest, session_id: session }));
		this.send({ type: 'unheard', last, queued });
		this.cutOff();
		this.finish();
		this.deps.left?.(device, ended);
	}

	/** The person signed out: what still waits for a connection is dropped. */
	forget() {
		this.forgotten++;
	}

	/** Goes on delivering what was said, without a microphone, over `sock` and
	 *  then new connections. The server knows what it has dealt with already. */
	private handOver(sock: SocketLike | null) {
		const left = [...this.undelivered];
		let until = Date.now() + HAND_OVER_MS;
		const { forgotten } = this;
		const { answers } = this;
		const url = voiceSocketUrl(this.sessionId, this.language, this.multi);
		const hello: VoiceClientMsg[] = [
			this.mode(),
			...(this.multi ? [{ type: 'roster', sessions: this.roster() } as const] : [])
		];
		const { staged } = this;
		const { conversation } = this;
		let { dealt } = this;
		let tries = 0;
		let failed = false;
		let told = !!sock;

		const to = this.addressee ?? this.sessionId;
		// Goes on once the call itself has nothing in writing any more.
		const write = (going = inWriting(left)) => this.deps.writing?.(`${conversation} last`, going ? to : null);
		write();
		const deal = (n: number) => {
			if (n <= 0) return;
			left.splice(0, n);
			dealt += n;
			write();
		};
		const say = (s: SocketLike) => {
			for (const u of left) for (const m of u.messages) s.send(m);
		};
		const over = () => {
			if (!left.length) return;
			if (forgotten !== this.forgotten) return write(false);
			if (this.deps.signedIn?.() === false) {
				until += CHECK_MS;
				setTimeout(over, CHECK_MS);
				return;
			}
			if (!failed && answers && Date.now() < until) {
				setTimeout(again, RETRY_MS[Math.min(tries++, RETRY_MS.length - 1)]);
				return;
			}
			write(false);
			this.toldUnsent = false;
			this.unsent();
			this.deps.notSent?.();
			if (!told) this.farewell();
		};
		/** `counted`: utterances this connection has said are dealt with. */
		const use = (s: SocketLike, counted: number, resuming: boolean) => {
			this.closing = s;
			const end = () => {
				clearTimeout(timer);
				if (this.closing === s) this.closing = null;
				this.drop(s);
				over();
			};
			let timer = setTimeout(end, TRANSCRIPT_WAIT_MS);
			const wait = (ms: number) => {
				clearTimeout(timer);
				timer = setTimeout(end, ms);
			};
			s.onerror = null;
			s.onclose = end;
			s.onmessage = (ev) => {
				const msg = parse(ev.data);
				switch (msg?.type) {
					case 'resumed':
						if (!resuming) break;
						resuming = false;
						deal(msg.utterances - dealt);
						if (left.length) {
							say(s);
							wait(TRANSCRIPT_WAIT_MS + left.reduce((n, u) => n + u.bytes, 0) / UPLOAD_BYTES_PER_MS);
						} else {
							this.dealtWith({ sent: true });
							end();
						}
						break;
					case 'delivered':
						deal(msg.utterances - counted);
						counted = msg.utterances;
						this.dealtWith(msg);
						if (!msg.sent && !msg.quiet) this.deps.notSent?.();
						break;
					case 'undelivered':
						if (!msg.turn_id) write(false);
						this.returned(msg);
						break;
					case 'handed':
						this.deps.handed?.(msg);
						write(false);
						break;
					case 'received':
						this.deps.received?.(msg.session_id, msg.turn_id);
						break;
					case 'error':
						failed = true;
						this.error = msg.message;
						this.unsent();
						break;
					case 'transcript':
						wait(DELIVERY_WAIT_MS + ([...staged.values()].some((f) => !f.files) ? ATTACH_WAIT_MS : 0));
						break;
					case 'attached':
						this.attached(msg.id);
						break;
				}
			};
		};
		const again = () => {
			if (forgotten !== this.forgotten || this.deps.signedIn?.() === false) return over();
			const s = this.deps.connect(url);
			s.binaryType = 'arraybuffer';
			use(s, 0, true);
			s.onopen = () => {
				for (const m of [...hello, ...staged.values()]) s.send(JSON.stringify(m));
				s.send(JSON.stringify({ type: 'resume', conversation, utterances: dealt, again: true, silent: true }));
				s.send(JSON.stringify({ type: 'end' }));
				told = true;
			};
		};
		if (sock) use(sock, this.delivered, this.resuming);
		else over();
	}

	/** The call ended without a connection: the server hears it on the first one
	 *  there is, unless it has heard of a newer call from here. */
	private farewell() {
		const until = Date.now() + REMEMBERED_MS;
		const url = voiceSocketUrl(this.sessionId, this.language, this.multi);
		const { conversation, dealt, forgotten } = this;
		let tries = 0;
		const again = () => {
			if (forgotten !== this.forgotten) return;
			if (Date.now() > until || (this.answers && this.conversation !== conversation)) return;
			if (this.socket || this.deps.signedIn?.() === false) {
				setTimeout(again, CHECK_MS);
				return;
			}
			const s = this.deps.connect(url);
			s.onopen = () => {
				s.onclose = null;
				s.send(JSON.stringify({ type: 'resume', conversation, utterances: dealt, again: true, silent: true }));
				s.send(JSON.stringify({ type: 'end' }));
				s.close();
			};
			s.onclose = () => setTimeout(again, RETRY_MS[Math.min(tries++, RETRY_MS.length - 1)]);
		};
		again();
	}

	private closeQuestion() {
		this.question = null;
		this.tellWriting();
		this.deps.talk?.({ type: 'closed' });
	}

	/** The question is gone with its connection, and with it the words it was
	 *  about. An answer to it is not said again: it would go out as a message. */
	private loseQuestion() {
		if (!this.question) return;
		this.closeQuestion();
		if (this.undelivered.at(-1)?.over === false) {
			this.undelivered.pop();
			this.chunker.cancel();
			this.endTrail();
			this.gate.speechEnd();
			this.hearing = false;
		}
		this.opening = null;
		for (const u of this.undelivered) {
			u.messages = [JSON.stringify({ type: 'utterance_end' })];
			u.returned = true;
		}
		this.tellWriting();
		this.unsent();
		this.deps.notSent?.();
	}

	toggleMute() {
		this.setMuted(!this.muted && !this.asleep);
	}

	setMuted(muted: boolean) {
		if (!this.active) return;
		if (this.asleep && !muted) return this.wake();
		if (muted === this.muted) return;
		const known = this.asleep;
		this.asleep = false;
		this.notHeard();
		this.muted = muted;
		if (this.muted) {
			this.hushUp();
			this.micSettled();
			this.vad?.pause();
			this.dropSpeech();
			this.endTrail();
			this.gate.speechEnd();
			this.hearing = false;
			this.level = 0;
			this.owesOn = false;
			if (!known) this.tellMuted(true);
			return;
		}
		this.owesOn = this.owesOff = true;
		if (this.staleMic) this.restartMic();
		else void this.unmuteMic();
	}

	private notHeard() {
		this.short.reset();
		this.dropPiece();
		this.talked = null;
		this.inSpeech = this.rejoin = this.first = false;
	}

	private sleep() {
		this.asleep = true;
		this.dropPiece();
		this.dropSpeech();
		this.endTrail();
		this.clearEcho();
		this.gate.speechEnd();
		this.hearing = false;
		this.level = 0;
		this.short.reset();
		this.tellMuted(true);
	}

	/** The page says that the microphone is off or on, or it sounds. A reply is
	 *  neither cut nor covered by a word, nor is the user. */
	private tellMuted(muted: boolean, talking = false) {
		const { muteCue } = this.deps.prefs();
		if (muteCue === 'none') return;
		const { words } = this.deps;
		if (muteCue === 'say' && !talking && !this.sounds && words?.say(muted ? 'muted' : 'unmuted', this.callVoice, this.whisper, () => {
			this.wordedAt = Date.now();
			this.holdReply();
		})) return this.holdReply();
		this.play(muted ? 'mute' : 'unmute', this.pitch);
	}

	/** A reply waits for the user, and for the word the page is saying. */
	private holdReply() {
		this.deps.player.hold(!this.gate.open || !!this.deps.words?.playing);
	}

	/** The page's own word sounds, or still rings. */
	private get wording(): boolean {
		return !!this.deps.words?.playing || Date.now() - this.wordedAt < ECHO_DECAY_MS;
	}

	private holdSpeech() {
		this.held = true;
		this.heldFrames = this.heldPause = 0;
		this.chunker.hold();
	}

	private dropHeldSpeech() {
		this.held = false;
		this.chunker.cancel();
		this.chunker.forget();
	}

	/** Speech that began while the page said its word is the user's once it is
	 *  louder than that, or goes on after it. */
	private hearOwnWord(frame: Float32Array, speechProb: number, over: boolean | null) {
		if (!this.held) return;
		if (this.overReply()) {
			this.dropHeldSpeech();
			this.echo = true;
			return;
		}
		const speech = this.isSpeech(speechProb);
		this.heldPause = speech ? 0 : this.heldPause + frame.length;
		if (this.heldPause * 1000 >= WORD_PAUSE_MS * this.sampleRate) {
			this.chunker.forget();
			this.heldFrames = 0;
		}
		if (this.wording ? over && speechProb >= BARGE_IN_PROB : speech) this.heldFrames++;
		if (this.heldFrames < SOMEONE_FRAMES) return;
		this.held = false;
		this.deps.words?.stop();
		this.listen();
	}

	/** What the user goes on to say after "unmute" is theirs. */
	private wake(said = false) {
		this.asleep = false;
		this.chunker.forget();
		const going = said && !this.overReply() ? [...this.short.current] : [];
		if (!said) this.short.reset();
		this.tellMuted(false, going.length > 0);
		if (going.length) {
			this.chunker.hold();
			for (const frame of going) this.chunker.frame(frame, 1);
			this.listen();
		} else if (this.inSpeech && this.wording) this.holdSpeech();
		else this.rejoin = this.inSpeech;
	}

	/** A short piece of speech may be a command. Not one within a longer
	 *  utterance, nor what a session says aloud. */
	private hearCommand(frame: Float32Array, speechProb: number) {
		if (!this.commands || !this.deps.prefs().voiceMute) return;
		if (NAMES_COMMAND.test(this.sounding?.text ?? '')) this.commandNamedAt = Date.now();
		if (this.elsewhere || this.wording || Date.now() - this.commandNamedAt < COMMAND_ECHO_MS) return this.short.reset();
		const speech = speechProb >= (this.whisper ? WHISPER_DETECTION.positiveSpeechThreshold : COMMAND_SPEECH_PROB);
		if (speech) this.wentOn += frame.length;
		const piece = this.short.frame(frame, speech);
		if (!piece) return;
		const alone = this.first || !this.chunker.active;
		this.first = false;
		if (!piece.samples || (!this.asleep && !alone)) return;
		if (this.socket?.readyState !== 1 || this.resuming) return;
		this.wentOn = 0;
		this.send({ type: 'peek' });
		this.push(this.socket, floatToPcm16(piece.samples));
	}

	/** The same over a reply, for a word that stops it. */
	private hearStopWord(frame: Float32Array, speechProb: number, over: boolean | null) {
		const { stopWords, bargeInLevel } = this.deps.prefs();
		// The reply's echo is no speech of the user's: it would never pause.
		const theirs = over !== false || bargeInLevel === 'any';
		const speech = theirs && speechProb >= (this.whisper ? WHISPER_DETECTION.positiveSpeechThreshold : COMMAND_SPEECH_PROB);
		if (speech) this.overWentOn += frame.length;
		if (!this.stops || !stopWords.length || this.elsewhere || !(this.sounds || this.overPieceOpen)) return this.dropPiece();
		if (speech) this.overPieceOpen = true;
		const piece = this.overPiece.frame(frame, speech);
		if (!piece) return;
		this.overPieceOpen = false;
		if (!piece.samples || this.socket?.readyState !== 1 || this.resuming) return;
		this.overWentOn = 0;
		this.send({ type: 'stop_peek' });
		this.push(this.socket, floatToPcm16(piece.samples));
	}

	private dropPiece() {
		this.overPiece.reset();
		this.overPieceOpen = false;
	}

	/** A session is being read aloud, or about to be. */
	private get sounds(): boolean {
		return this.status === 'speaking' || this.deps.player.playing;
	}

	/** Said to the page: it stops the reply, and nothing of it is sent. */
	private stopSaid(word: string) {
		if (this.muted || this.asleep || this.overWentOn * 1000 >= WENT_ON_MS * this.sampleRate) return;
		if (this.readLast.some((l) => Date.now() - l.until < STOP_ECHO_MS && says(l.text, word))) return;
		if (says(this.sounding?.text ?? '', word)) return;
		const heard = this.overPieceHeard;
		this.overPieceHeard = false;
		if (this.sounds) {
			if (this.deps.prefs().bargeIn) this.talkOver();
			else this.stopReading();
		}
		if (!heard || !this.chunker.active) return;
		this.dropSpeech();
		this.endTrail();
		this.gate.speechEnd();
		this.hearing = false;
	}

	private wasRead() {
		if (!this.sounding) return;
		const now = Date.now();
		this.readLast = this.readLast.filter((l) => now - l.until < 2 * STOP_ECHO_MS);
		this.readLast.push({ text: this.sounding.text, until: now });
	}

	private obey(command: VoiceCommand) {
		if (this.muted) return;
		if (command === 'unmute') {
			if (this.asleep) this.wake(true);
			return;
		}
		const goesOn = this.chunker.active && this.wentOn * 1000 >= WENT_ON_MS * this.sampleRate;
		if (!this.asleep && !goesOn) this.sleep();
	}

	/** The switch and the stop words in the settings. */
	syncCommands() {
		if (!this.socket || !this.opened) return;
		const { voiceMute: commands, stopWords } = this.deps.prefs();
		if (!commands && this.asleep) this.setMuted(true);
		this.send({ type: 'mode', commands, stop_words: stopWords });
	}

	private async unmuteMic() {
		const stuck = this.micAskedAt !== null && Date.now() - this.micAskedAt >= MIC_WAIT_MS;
		if (stuck || this.micRetryAt !== null) return this.renewMic();
		this.awaitMic();
		const { vad } = this;
		if (!vad) return;
		try {
			await this.openMic(vad);
		} catch {
			if (this.vad === vad && !this.muted) this.micGone();
		}
	}

	private async openMic(vad: VadHandle) {
		this.micAskedAt ??= Date.now();
		try {
			await vad.start();
		} catch (e) {
			if (this.vad === vad) this.micAskedAt = 0;
			throw e;
		}
		if (this.vad !== vad) return;
		this.micAskedAt = null;
		this.hadMic = true;
		this.micSettled();
		if (!this.owesOn || this.muted) return;
		this.owesOn = false;
		this.tellMuted(false);
	}

	/** Whoever unmutes without looking hears that nobody hears them. */
	private micGone() {
		this.mic = 'unavailable';
		if (this.owesOn && this.owesOff && this.deps.prefs().muteCue !== 'none') this.play('unsent', this.pitch);
		this.owesOff = false;
	}

	private awaitMic() {
		this.micSettled();
		this.mic = 'opening';
		const timer = setTimeout(() => this.micGone(), MIC_WAIT_MS);
		const page = globalThis.document;
		const seen = () => {
			if (page.visibilityState === 'visible') this.renewMic();
		};
		page?.addEventListener('visibilitychange', seen);
		this.endMicWait = () => {
			clearTimeout(timer);
			page?.removeEventListener('visibilitychange', seen);
		};
	}

	private micSettled() {
		this.endMicWait?.();
		this.endMicWait = null;
		this.mic = null;
	}

	/** A detector still opening its microphone closes it once it is open. */
	private renewMic(closeMs = 0) {
		const closed = this.vad?.destroy();
		this.vad = null;
		this.micAskedAt = null;
		this.micRetryAt = null;
		if (!this.muted) this.awaitMic();
		const wait = closed && closeMs ? Promise.race([closed, new Promise<void>((r) => setTimeout(r, closeMs))]) : null;
		void this.startMic(wait);
	}

	setLanguage(language: SpokenLanguage) {
		if (language === this.language) return;
		this.language = language;
		this.send({ type: 'mode', language });
	}

	/** The detector and the microphone take their settings when opened, so a
	 *  running loop reopens both; what was being said goes out first. */
	setWhisper(whisper: boolean) {
		if (whisper === this.whisper) return;
		this.whisper = whisper;
		if (this.socket) this.restartMic();
	}

	private restartMic() {
		this.staleMic = false;
		this.sendNow();
		this.chunker.cancel();
		this.chunker.setWhole(this.whisper);
		this.chunker.setPreRollMs(null);
		this.clearEcho();
		this.endTrail();
		this.room = null;
		this.hiss = null;
		this.guard = null;
		this.gate.speechEnd();
		if (!this.opened) return;
		this.renewMic(MIC_CLOSE_MS);
	}

	/** What was being heard is not the user's, or not for sending. */
	private dropSpeech() {
		if (this.chunker.active && !this.suspect && !this.unsure) this.send({ type: 'speech_drop' });
		this.suspect = false;
		this.endFaint();
		this.chunker.cancel();
	}

	/** Ends the utterance being heard and sends it without waiting for the
	 *  end of speech; the rest of that speech is ignored. */
	sendNow() {
		if (this.suspect) this.dropSpeech();
		if (!this.chunker.active) return;
		if (this.unsure) this.address();
		this.chunker.end();
		this.endTrail();
		this.send({ type: 'send_now' });
		this.gate.speechEnd();
		this.hearing = false;
	}

	/** The sessions the user can call changed. With a second one the server
	 *  is connected to again, and what was said meanwhile is kept. */
	syncSessions() {
		const multi = this.deps.prefs().sessions.length > 1;
		if (multi === this.multi) return this.sendRoster();
		this.multi = multi;
		const sock = this.socket;
		if (!sock || !this.opened || this.retry) return;
		this.drop(sock);
		this.lost();
	}

	/** These uploaded files go with the next message to the session; `null`
	 *  while they upload, none to take them back. */
	attach(session: string, id: string, files: string[] | null) {
		const to = this.heirs.get(session) ?? session;
		const msg = { type: 'attach', id, session_id: to, files } as const;
		if (files && !files.length) this.staged.delete(to);
		else this.staged.set(to, msg);
		if (!this.socket && this.closing?.readyState === 1) this.closing.send(JSON.stringify(msg));
		else this.send(msg);
	}

	private attached(id: string) {
		for (const [session, msg] of this.staged) if (msg.id === id) this.staged.delete(session);
		this.deps.attached?.(id);
	}

	private sendRoster() {
		if (!this.multi) return;
		const sessions = this.roster();
		this.up.keep(sessions.map((s) => s.id));
		this.tellQueued();
		this.toldRoster = JSON.stringify(sessions);
		this.send({ type: 'roster', sessions });
	}

	/** The files of a session go to the one that continues it. */
	private passOn(from: string, to: string) {
		for (const [old, heir] of this.heirs) if (heir === from) this.heirs.set(old, to);
		this.heirs.set(from, to);
		const msg = this.staged.get(from);
		if (!msg || this.staged.has(to)) return;
		this.staged.delete(from);
		this.attach(to, msg.id, msg.files);
	}

	private roster() {
		const { voiceOf } = this.deps;
		return this.deps.prefs().sessions.map(({ id, name, voice }) => ({ id, name, voice: voiceOf?.(id) ?? voice }));
	}

	/** Empty for the instance's voice. Of several sessions, each has its own in
	 *  the roster. */
	private get wantedVoice(): string {
		return (this.multi ? undefined : this.deps.voiceOf?.(this.sessionId)) ?? this.deps.prefs().voice ?? '';
	}

	/** What the session the talk is with speaks with. */
	private get callVoice(): string {
		const { voiceOf, prefs } = this.deps;
		const own = voiceOf?.(this.sessionId) ?? prefs().sessions.find((s) => s.id === this.sessionId)?.voice;
		return own ?? prefs().voice ?? '';
	}

	/** Has the page's words made in the voice of the call. */
	syncWords() {
		if (this.active && this.deps.prefs().muteCue === 'say') this.deps.words?.prepare(this.callVoice);
	}

	/** Another voice was picked: the next sentence has it. */
	syncVoice() {
		this.syncWords();
		if (!this.socket || !this.opened) return;
		if (this.multi && JSON.stringify(this.roster()) !== this.toldRoster) this.sendRoster();
		const voice = this.wantedVoice;
		if (voice === this.toldVoice) return;
		this.toldVoice = voice;
		this.send({ type: 'mode', voice });
	}

	/** The microphone is to be opened with other settings. Not while muted, nor
	 *  over a reply: then after it. */
	micChanged() {
		if (!this.socket || !this.opened) return;
		this.staleMic = true;
		this.freshenMic();
	}

	private freshenMic() {
		if (!this.staleMic || this.muted || this.status === 'speaking' || this.deps.player.playing) return;
		this.restartMic();
	}

	/** Takes back the message that is about to go. */
	cancelHold() {
		if (this.question) this.question = 'answered';
		this.tellWriting(false);
		this.send({ type: 'cancel' });
		this.deps.talk?.({ type: 'silent' });
	}

	/** Says whom the unclear message was for. */
	answer(sessionId: string) {
		if (this.question) this.question = 'answered';
		this.addressee = sessionId;
		this.tellWriting();
		this.lastSentAt = Date.now();
		this.send({ type: 'answer', session_id: sessionId });
	}

	/** Speaks with this session from now on, when there may be several. The
	 *  server says when it has moved there. */
	focus(sessionId: string) {
		if (!this.several || sessionId === this.sessionId) return;
		this.picked = sessionId;
		this.pickedAfter = this.undelivered.filter((u) => u.over).length;
		this.send({ type: 'focus', session_id: sessionId });
	}

	/** A voice note that is said aloud here is not to play by itself. */
	saysNote(id: string): boolean {
		return this.active && this.up.has(id);
	}

	setOthersSpeak(on: boolean) {
		this.othersSpeak = on;
		if (!on) this.hushUp();
	}

	/** Nobody talks, is being heard or works on an answer, and the user would
	 *  be heard if they began. */
	private get free(): boolean {
		return (
			this.status === 'listening' &&
			this.server === 'listening' &&
			this.othersSpeak &&
			!this.muted &&
			this.mic === null &&
			!this.hearing &&
			(!this.chunker.active || this.unsure) &&
			this.trail === null &&
			this.barging === null &&
			this.gate.open &&
			!this.undelivered.length &&
			this.question !== 'open' &&
			!this.deps.player.playing &&
			!this.wording &&
			!this.elsewhere &&
			!this.deps.quietHours?.()
		);
	}

	private letSpeakUp() {
		if (!this.up.sessions.length && !this.up.speaking) return;
		const now = Date.now();
		if (this.deps.player.playing) this.up.alive(now);
		if (this.up.lost(now)) this.giveUp();
		const turn = this.up.due(this.free, now);
		if (turn) this.giveWord(turn);
	}

	/** The session in focus needs no announcement. */
	private giveWord({ session, lines }: Turn) {
		this.upLines.clear();
		this.upSaid = null;
		this.tellQueued();
		const speak = () => {
			this.cue = null;
			this.send({ type: 'speak_up', session_id: session, lines: [...lines] });
		};
		if (session === this.sessionId) return speak();
		this.play('aside', sessionPitch(session));
		this.cue = setTimeout(speak, CUE_MS);
	}

	/** A line of the session speaking up was heard to its end. */
	private upHeard() {
		if (this.upSaid === null) return;
		this.up.heard(this.upSaid, Date.now());
		this.upSaid = null;
	}

	/** It stops at once; what it had not said yet waits for the next silence. */
	private hushUp() {
		if (!this.up.speaking) return;
		this.up.stop();
		this.silenceUp();
	}

	/** It cannot be said aloud. It is in its conversation, as any message, and
	 *  trying again would only knock again. */
	private giveUp() {
		const session = this.up.giveUp();
		this.silenceUp();
		if (session) this.deps.unheard?.([session]);
	}

	private silenceUp() {
		this.upSaid = null;
		if (this.cue) clearTimeout(this.cue);
		else this.send({ type: 'hush' });
		this.cue = null;
		this.deps.player.skip(this.upLines);
		this.upLines.clear();
		this.tellQueued();
	}

	private tellQueued() {
		this.deps.talk?.({ type: 'queued', sessions: this.up.sessions });
	}

	/** Something is read, or is about to be. */
	get reading(): boolean {
		return this.active && (this.sounding !== null || this.status === 'speaking');
	}

	/** Silences what is read and what waits behind it. The agent works on, and
	 *  its next answer is read again. */
	stopReading() {
		this.talked = null;
		const other = this.up.speaking;
		this.up.drop();
		if (other) this.silenceUp();
		else {
			this.tellQueued();
			this.dropHeld();
		}
	}

	/** The user talks over the reply: with `bargeIn` this stops the agent too. */
	interrupt() {
		this.talked = null;
		this.hushUp();
		this.endAwait();
		this.cutOff();
		this.minGen = Math.max(this.minGen, this.lineGen) + 1;
		this.cutReply('interrupt');
	}

	private mode(): VoiceClientMsg {
		const p = this.deps.prefs();
		return {
			type: 'mode',
			barge_in: p.bargeIn,
			spoken_style: p.spokenStyle,
			voice: this.wantedVoice || null,
			language: this.language,
			commands: p.voiceMute,
			stop_words: p.stopWords
		};
	}

	private sendMode() {
		this.toldVoice = this.wantedVoice;
		this.send(this.mode());
	}

	private async startMic(closed: Promise<void> | null = null) {
		const run = ++this.micRun;
		const current = () => this.micRun === run;
		if (closed) {
			await closed;
			if (!current()) return;
		}
		try {
			const vad = await this.deps.vad(
				{
					onSpeechStart: () => {
						if (current()) this.onSpeechStart();
					},
					onSpeechEnd: () => {
						if (current()) this.onSpeechEnd();
					},
					onMisfire: () => {
						if (!current()) return;
						this.inSpeech = this.rejoin = false;
						if (this.asleep) return;
						if (this.held) return this.dropHeldSpeech();
						if (this.resumed || this.audible) return this.onSpeechEnd();
						this.clearEcho();
						this.dropSpeech();
						this.gate.speechEnd();
						this.hearing = false;
					},
					onFrame: (frame, prob) => {
						if (current()) this.onFrame(frame, prob);
					},
					onLost: () => {
						if (current()) this.micChanged();
					}
				},
				{ endOfTurnMs: this.deps.prefs().endOfTurnMs, whisper: this.whisper }
			);
			if (!current()) {
				vad.destroy();
				return;
			}
			this.vad = vad;
			if (this.muted) vad.pause();
			else await this.openMic(vad);
			if (current() && this.status === 'connecting') this.setServer('listening');
		} catch (e) {
			if (!current()) return;
			if (!this.hadMic) return this.fail(e instanceof Error ? e.message : 'microphone unavailable');
			void this.vad?.destroy();
			this.vad = null;
			this.micSettled();
			// Asking again after a refusal could open the browser's question each time.
			const refused = (e as Error | null)?.name === 'NotAllowedError';
			this.micRetryAt = refused ? Number.POSITIVE_INFINITY : Date.now() + MIC_RETRY_MS;
			if (!this.muted) this.micGone();
		}
	}

	/** What the microphone hears over a reply may be its own echo. Without
	 *  barge-in it is never recorded nor allowed to cut the reply; with it,
	 *  only sustained speech does. A reply the gate holds is neither. */
	private onSpeechStart() {
		this.inSpeech = true;
		if (this.muted || this.asleep) return;
		if (this.trail !== null) {
			this.trail = null;
			this.resumed = true;
			return;
		}
		if (this.faint !== null) {
			this.faint = null;
			return;
		}
		if (this.overReply()) {
			this.talked = this.sounds && !this.elsewhere ? new TalkedOver() : null;
			if ((this.deps.prefs().bargeIn || this.up.speaking) && !this.elsewhere) {
				this.barging = 0;
				this.bargeRun = 0;
				this.bargeGap = 0;
				this.echoRun = 0;
			} else this.echo = true;
			return;
		}
		if (this.wording) return this.holdSpeech();
		if (this.toning && this.someone < SOMEONE_FRAMES) {
			this.suspect = true;
			this.first = true;
			this.begin();
			return;
		}
		this.listen();
	}

	private get toning(): boolean {
		return Date.now() - this.tonedAt < TONE_MS;
	}

	/** The detector takes our own sound for speech, and someone may talk over it. */
	private hearOwnSound(frame: Float32Array, speechProb: number) {
		if (!this.toning && !this.suspect) {
			if (this.chunker.active) return;
			this.before.push(rms(frame));
			if (this.before.length > ROOM_FRAMES) this.before.shift();
			return;
		}
		if (this.overReply()) {
			// The reply's echo now; what comes after it is judged as after any reply.
			if (this.suspect) this.dropSpeech();
			else return;
			this.echo = true;
			return;
		}
		if (this.toning ? this.ownSound(frame).someoneElse(frame, this.roomBefore) : this.isSpeech(speechProb)) this.someone++;
		if (!this.suspect || this.someone < SOMEONE_FRAMES) return;
		this.suspect = false;
		this.announce();
	}

	private get pitch(): number {
		return this.multi ? sessionPitch(this.sessionId) : 1;
	}

	private ownSound(frame: Float32Array): OwnSound {
		const key = `${this.toned} ${frame.length} ${this.tonedPitch}`;
		let own = this.ownSounds.get(key);
		if (!own) {
			const hz = this.toned.flatMap((t) => TONE_HZ[t].map((f) => f * this.tonedPitch));
			own = new OwnSound(hz, frame.length, this.sampleRate);
			this.ownSounds.set(key, own);
		}
		return own;
	}

	private get roomBefore(): number {
		const levels = [...this.before].sort((a, b) => a - b);
		return levels[Math.floor(levels.length * ROOM_SHARE)] ?? 0;
	}

	private isSpeech(prob: number): boolean {
		return prob >= (this.whisper ? WHISPER_DETECTION : SPEECH_AFTER_REPLY).positiveSpeechThreshold;
	}

	private overReply(): boolean {
		return (
			this.status === 'speaking' ||
			this.deps.player.playing ||
			this.elsewhere ||
			Date.now() - this.quietAt < ECHO_TAIL_MS
		);
	}

	private get elsewhere(): boolean {
		return this.deps.playingElsewhere?.() ?? false;
	}

	private clearEcho() {
		this.echo = false;
		this.talked = null;
		this.barging = null;
		this.late = null;
	}

	private listen(overVoice = false) {
		const { active } = this.chunker;
		this.overPieceHeard = false;
		this.begin(overVoice);
		if (active) {
			this.gate.speechStart();
			this.hearing = true;
		} else {
			this.first = true;
			this.announce();
		}
	}

	private announce() {
		this.hushUp();
		this.address();
		this.gate.speechStart();
		this.hearing = true;
	}

	/** An utterance begins with what is kept from before it. */
	private begin(overVoice = false) {
		if (this.chunker.active) return;
		const from = Date.now() - this.chunker.keptMs;
		// Of what the page plays elsewhere nobody knows the words to compare with.
		const elsewhere = (this.deps.elsewhereUntil?.() ?? 0) + STOP_ECHO_MS;
		const clean = !overVoice && from >= this.quietAt + ECHO_DECAY_MS / 2 && from >= elsewhere;
		const read = this.readLast.filter((l) => from - l.until < STOP_ECHO_MS).map((l) => l.text);
		this.readBefore = clean ? read : null;
		this.chunker.start();
	}

	private address() {
		const to = this.up.answers(Date.now());
		if (to || !inWriting(this.undelivered)) this.addressee = to ?? null;
		this.send({ type: 'speech_start', ...(to && to !== this.sessionId && { to }) });
	}

	private onFrame(frame: Float32Array, speechProb: number) {
		this.reconnect();
		this.letSpeakUp();
		if (this.muted) return;
		this.hearCommand(frame, speechProb);
		if (this.asleep) return this.hearElsewhere();
		this.level = frameLevel(frame);
		this.hearOwnSound(frame, speechProb);
		this.hearElsewhere();
		const over = this.overEcho(frame, speechProb);
		this.hearStopWord(frame, speechProb, over);
		this.keepFromBefore(frame);
		this.hearOwnWord(frame, speechProb, over);
		if (this.afterReply(frame, speechProb)) return;
		if (this.rejoin && speechProb >= COMMAND_SPEECH_PROB && !this.overReply()) {
			this.rejoin = false;
			this.listen();
		}
		if (this.unsure && this.overReply()) this.endSpeech();
		if (this.deps.player.playing || this.elsewhere) this.readBefore = null;
		this.chunker.frame(frame, speechProb);
		this.hearFaint(frame, speechProb);
		if (this.trail !== null) {
			this.trail += frame.length;
			const over = this.trail * 1000 >= TRAIL_MAX_MS * this.sampleRate;
			if (over || !this.room?.talking) this.endSpeech();
		}
		this.countTalk(frame, speechProb, over);
		if (this.barging === null) return;
		const { bargeInMs } = this.deps.prefs();
		const enough = this.up.speaking ? Math.min(SPEAK_UP_STOP_MS, bargeInMs) : bargeInMs;
		if (this.barging * 1000 < enough * this.sampleRate) return;
		this.barging = null;
		const alone = this.overPieceOpen && this.bargeRun <= this.overPiece.kept;
		if (this.sounds || this.up.speaking) this.talkOver();
		this.listen(true);
		this.overPieceHeard = alone;
	}

	/** Adds up how long the user talks over a reply. */
	private countTalk(frame: Float32Array, speechProb: number, over: boolean | null) {
		const sure = speechProb >= BARGE_IN_PROB;
		const counts = over || this.deps.prefs().bargeInLevel === 'any';
		if (this.barging !== null) {
			const gap = BARGE_IN_GAP_MS * this.sampleRate;
			if (sure) this.barging = Math.max(0, this.barging + frame.length * (counts ? 1 : over === null ? -UNCLEAR : -1));
			this.bargeGap = speechProb < BARGE_IN_RESET_PROB ? this.bargeGap + frame.length : 0;
			if (this.bargeGap * 1000 > gap) this.barging = 0;
			// Its first words are kept while it is too early to tell, and through a
			// moment that passes for the echo.
			const echo = over === false && this.guard?.certain;
			this.echoRun = echo || speechProb < BARGE_IN_RESET_PROB ? this.echoRun + frame.length : 0;
			const mayBe = this.barging > 0 || this.echoRun * 1000 <= gap;
			this.bargeRun = mayBe ? this.bargeRun + frame.length : 0;
		}
		if (!this.talked || !sure || over === false || !this.deps.player.playing) return;
		const ms = (n: number) => (n * 1000) / this.sampleRate;
		this.talked.frame(ms(frame.length), {
			heard: rms(frame),
			reply: this.deps.player.level,
			over: !!counts,
			counted: ms(this.barging ?? 0)
		});
	}

	/** Somebody talked over a reply that went on: the server's log says why. */
	private reportTalk() {
		const { bargeIn, bargeInMs } = this.deps.prefs();
		const report = this.cutting ? null : this.talked?.report(bargeIn, bargeInMs, this.guard?.level ?? null);
		this.talked = null;
		if (report) this.send(report);
	}

	/** The user talks over whoever is read. */
	private talkOver() {
		this.talked = null;
		if (this.up.speaking) this.hushUp();
		else this.interrupt();
	}

	/** Something else starts playing: what was being said is over, and what
	 *  follows is not the user. */
	private hearElsewhere() {
		this.paused = this.elsewhere;
		if (!this.paused) return;
		this.quietAt = Date.now();
		if (!this.chunker.active) return;
		if (this.suspect) this.dropSpeech();
		else this.endSpeech();
		this.echo = true;
	}

	/** Whether the reply's echo cannot account for this frame; null when it is too
	 *  early to tell. */
	private overEcho(frame: Float32Array, speech: number): boolean | null {
		if (!this.ringing()) {
			this.guard?.settle();
			return true;
		}
		this.guard ??= new EchoGuard((frame.length * 1000) / this.sampleRate);
		const { player, words } = this.deps;
		const { level, spot } = words?.playing ? words : player;
		const louder = this.deps.prefs().bargeInLevel === 'louder' ? 'louder' : 'normal';
		return this.guard.frame(rms(frame), level, louder, { mic: frame, spot, speech });
	}

	private ringing(): boolean {
		return this.deps.player.playing || this.elsewhere || this.wording || Date.now() - this.quietAt < ECHO_DECAY_MS;
	}

	/** Audio from before an utterance never reaches back into a reply: over one,
	 *  only what the user may be saying is kept. */
	private keepFromBefore(frame: Float32Array) {
		if (this.whisper) {
			this.room ??= new RoomLevel((frame.length * 1000) / this.sampleRate);
			this.room.frame(this.level);
		}
		const rang = this.rang;
		this.rang = this.ringing();
		if (!this.rang) {
			if (rang && !this.barging && !this.held) this.chunker.forget();
			this.chunker.setPreRollMs(this.whisper ? WHISPER_PRE_ROLL_MS : null);
		} else if (this.barging === null) this.chunker.setPreRollMs(this.wording ? BARGE_IN_LEAD_MS : 0);
		else this.chunker.setPreRollMs((this.bargeRun * 1000) / this.sampleRate + BARGE_IN_LEAD_MS);
	}

	private endTrail() {
		this.trail = null;
		this.resumed = false;
		this.endFaint();
	}

	private endFaint() {
		this.faint = null;
		this.unsure = this.audible = false;
		this.unsureFor = 0;
	}

	/** In whisper mode what is audible over the room is heard, even if the
	 *  detector never scores it. */
	private hearFaint(frame: Float32Array, speechProb: number) {
		if (!this.whisper || this.ringing()) return;
		this.hiss ??= new Hiss((frame.length * 1000) / this.sampleRate, this.sampleRate);
		this.hiss.frame(frame, speechProb);
		if (this.unsure && this.hiss.likely) {
			this.unsure = false;
			this.announce();
		}
		// Well before a part of it would go out unannounced.
		if (this.unsure) {
			this.unsureFor += frame.length;
			if (this.unsureFor * 1000 >= TRAIL_MAX_MS * this.sampleRate) return this.endSpeech();
		}
		if (this.faint !== null) {
			this.faint += frame.length;
			const over = this.faint * 1000 >= TRAIL_MAX_MS * this.sampleRate;
			if (over || !this.hiss.heard(this.deps.prefs().endOfTurnMs)) this.endSpeech();
			return;
		}
		if (!this.hiss.starts) return;
		if (this.chunker.active) this.audible = true;
		else if (!this.echo && this.barging === null && !this.overReply() && !this.toning) {
			this.faint = 0;
			this.unsure = this.audible = this.first = true;
			this.begin();
		}
	}

	/** A reply's echo can hold speech open past its end, and an answer given
	 *  right after belongs to that same speech: once the reply is over, enough
	 *  of it counts as the user. */
	private afterReply(frame: Float32Array, speechProb: number): boolean {
		const ignoring = this.echo || this.barging !== null;
		if (!ignoring || this.overReply()) {
			this.late = null;
			return false;
		}
		const speech = this.whisper ? WHISPER_DETECTION : SPEECH_AFTER_REPLY;
		this.late ??= 0;
		this.chunker.frame(frame, speechProb);
		this.chunker.hold();
		if (speechProb >= speech.positiveSpeechThreshold) this.late += frame.length;
		if (this.late * 1000 >= speech.minSpeechMs * this.sampleRate) {
			this.clearEcho();
			this.listen(true);
		}
		return true;
	}

	private onSpeechEnd() {
		this.inSpeech = this.rejoin = false;
		this.reportTalk();
		if (this.asleep) return;
		if (this.held) return this.dropHeldSpeech();
		this.hearing = false;
		if (this.suspect) return this.dropSpeech();
		if (this.echo || this.barging !== null) {
			this.clearEcho();
			this.chunker.cancel();
			return;
		}
		if (this.whisper && this.chunker.active && this.room?.talking) {
			this.trail = 0;
			this.hearing = !this.unsure;
			return;
		}
		this.endSpeech();
	}

	private endSpeech() {
		const drop = this.muted || (this.unsure && !this.deps.silentOnNoise?.());
		if (this.unsure && !drop) this.address();
		this.hearing = false;
		if (drop) this.chunker.cancel();
		else this.chunker.end();
		this.endTrail();
		this.gate.speechEnd();
	}

	private sendPart(samples: Float32Array, last: boolean) {
		if (last) this.toldUnsent = false;
		this.lastSentAt = Date.now();
		if (last && this.readBefore) this.send({ type: 'quiet', after: this.readBefore });
		if (!last) {
			if (!samples.length) return;
			this.send({ type: 'part' });
			this.sendBinary(floatToPcm16(samples), false);
		} else if (samples.length) this.sendBinary(floatToPcm16(samples), true);
		else this.send({ type: 'utterance_end' });
	}

	private onMessage(data: unknown) {
		if (data instanceof ArrayBuffer) {
			this.deps.player.chunk(new Uint8Array(data));
			return;
		}
		const msg = parse(data);
		if (!msg) return;
		switch (msg.type) {
			case 'state':
				this.setServer(msg.state);
				break;
			case 'commands':
				this.commands = true;
				break;
			case 'command':
				this.obey(msg.command);
				break;
			case 'stop_words':
				this.stops = true;
				break;
			case 'stop':
				this.stopSaid(msg.word);
				break;
			case 'transcript':
				this.transcript = msg.text;
				if (this.question) {
					this.question = 'answered';
					this.tellWriting();
				}
				this.deps.talk?.({ type: 'said', session: this.sessionId, text: msg.text });
				this.error = null;
				if (!this.chunker.active || this.unsure) {
					this.awaitingReply = true;
					if (this.gate.userMessage()) this.dropHeld();
				}
				this.show();
				break;
			case 'speak_start': {
				const gen = Number.parseInt(msg.line_id, 10);
				if (Number.isFinite(gen)) {
					if (gen < this.minGen) break;
					this.lineGen = Math.max(this.lineGen, gen);
				}
				const up = msg.up ?? undefined;
				if (up !== undefined && !this.up.speaking) break;
				if (up === undefined) {
					this.endAwait();
					this.gate.reply();
				} else this.upLines.add(msg.line_id);
				const line: SpokenLine = {
					session: msg.session_id ?? this.sessionId,
					text: msg.text,
					...(msg.voice && { voice: msg.voice }),
					...(up !== undefined && { up })
				};
				this.lines.set(msg.line_id, line);
				if (this.socket) this.cameOver.set(line, this.socket);
				this.line = up === undefined ? { id: msg.line_id, text: msg.text } : null;
				this.deps.player.begin(msg.line_id);
				break;
			}
			case 'speak_end':
				if (this.line?.id === msg.line_id) this.heard.push(this.line.text);
				this.line = null;
				this.deps.player.end(msg.line_id);
				break;
			case 'delivered':
				this.dealtOff(msg.utterances - this.delivered);
				this.dealt += msg.utterances - this.delivered;
				this.delivered = msg.utterances;
				if (msg.sent) this.heard = [];
				if (this.question === 'answered') this.question = null;
				if (!inWriting(this.undelivered)) this.addressee = null;
				this.tellWriting();
				this.dealtWith(msg);
				this.deps.talk?.({ type: 'settled' });
				break;
			case 'undelivered':
				if (!msg.turn_id) {
					for (const u of this.undelivered) u.returned = u.over;
					this.tellWriting();
				}
				this.returned(msg);
				break;
			case 'handed':
				this.deps.handed?.(msg);
				// Now its words stand there; `delivered` follows.
				this.tellWriting(false);
				break;
			case 'received':
				this.deps.received?.(msg.session_id, msg.turn_id);
				break;
			case 'hold':
				this.addressee = msg.session_id;
				this.tellWriting();
				this.deps.talk?.({ type: 'hold', session: msg.session_id, text: msg.text, ms: msg.ms });
				break;
			case 'queued':
				this.up.add(
					{ id: msg.id, session: msg.session_id, text: msg.text, urgent: msg.urgent, replaces: msg.replaces },
					Date.now()
				);
				this.tellQueued();
				break;
			case 'ask':
				this.question = 'open';
				this.tellWriting();
				this.deps.talk?.({ type: 'ask', session: this.sessionId, text: msg.text, sessions: msg.sessions });
				break;
			case 'waiting':
				this.deps.talk?.({ type: 'waiting', sessions: msg.sessions });
				break;
			case 'superseded':
				this.up.renamed(msg.from, msg.to);
				if (this.addressee === msg.from) this.addressee = msg.to;
				this.deps.talk?.({ type: 'superseded', from: msg.from, to: msg.to });
				this.passOn(msg.from, msg.to);
				break;
			case 'resumed':
				this.ticket = msg.ticket ?? null;
				this.handedOver(msg.utterances);
				break;
			case 'moved':
				this.giveWay(msg.device, msg.ended);
				break;
			case 'attached':
				this.attached(msg.id);
				break;
			case 'pong':
				if (this.ping) this.ackedBytes = this.ping.sent;
				this.ping = null;
				break;
			case 'error':
				this.error = msg.message;
				if (this.undelivered.some((u) => u.over)) this.unsent();
				if (this.up.speaking && !this.cue && !this.deps.player.playing) this.giveUp();
				this.endAwait();
				this.show();
				break;
			case 'session':
				this.heard = [];
				if (!msg.follows) {
					if (this.question === 'open') this.closeQuestion();
					this.hushUp();
					this.up.moved();
					this.endAwait();
					this.cutOff();
					this.minGen = Math.max(this.minGen, this.lineGen + 1);
				}
				this.sessionId = msg.session_id;
				this.syncWords();
				if (!msg.follows) this.addressee = null;
				this.tellWriting();
				this.deps.moved?.(msg.session_id, msg.name);
				if (this.picked === msg.session_id) {
					const turn = this.up.take(msg.session_id, Date.now());
					if (turn) this.giveWord(turn);
				}
				this.picked = null;
				break;
			case 'listen':
				this.chunker.setLivePartMs(msg.part_ms);
				this.chunker.setMinPartMs(msg.min_part_ms ?? null);
				break;
		}
	}

	private dealtWith({ sent, quiet }: { sent: boolean; quiet?: boolean }) {
		if (!sent) this.unsent();
		else if (!quiet) this.tell('sent');
		this.toldUnsent = false;
	}

	/** The question is about words that are written down already. */
	private tellWriting(going = this.question !== 'open' && inWriting(this.undelivered)) {
		const to = going ? (this.addressee ?? this.sessionId) : null;
		if (to === this.toldWriting) return;
		this.toldWriting = to;
		this.deps.writing?.(this.conversation, to);
	}

	private returned({ session_id, text, turn_id }: { session_id: string; text: string; turn_id?: string }) {
		this.toldUnsent = false;
		this.unsent();
		this.endAwait();
		this.deps.undelivered?.(session_id, text, ...(turn_id ? [turn_id] : []));
	}

	private unsent() {
		if (!this.toldUnsent) this.tell('unsent');
		this.toldUnsent = true;
	}

	/** Never over a reply: by its end "sent" is no news, a failure still is. */
	private tell(tone: VoiceTone) {
		if (tone === 'unsent') this.owesUnsent = this.deps.player.playing;
		if (this.deps.player.playing || this.elsewhere || !this.deps.prefs().sentSound) return;
		this.play(tone, this.pitch);
	}

	private play(tone: VoiceTone, pitch: number) {
		const same = this.toning && pitch === this.tonedPitch;
		this.toned = same ? [...new Set([...this.toned, tone])].sort() : [tone];
		this.tonedPitch = pitch;
		this.tonedAt = Date.now();
		this.someone = 0;
		this.deps.tones?.play(tone, this.whisper, pitch);
	}

	/** The reply the user talked over is stale once their message is out:
	 *  the server stops speaking it but the agent's turn goes on. */
	private dropHeld() {
		this.cutOff();
		this.minGen = Math.max(this.minGen, this.lineGen) + 1;
		this.cutReply('skip');
	}

	private cutReply(how: 'interrupt' | 'skip') {
		if (this.socket?.readyState === 1) this.send({ type: how });
		else if (this.owedCut !== 'interrupt') this.owedCut = how;
	}

	private dealtOff(utterances: number) {
		this.undelivered.splice(0, utterances);
		this.pickedAfter = Math.max(0, this.pickedAfter - utterances);
	}

	private setServer(state: LiveStatus) {
		this.server = state;
		if (state === 'listening' && this.awaitingReply && !this.replyTimer) {
			this.replyTimer = setTimeout(() => {
				this.replyTimer = null;
				this.awaitingReply = false;
				if (this.socket) this.show();
			}, REPLY_GRACE_MS);
		}
		this.show();
	}

	/** The server marks a reply done once it is synthesized, long before the
	 *  queued audio has played, and briefly reports `listening` between a
	 *  transcript and the reply's first sentence. */
	private show() {
		if (this.playing && TALKING.has(this.server)) this.status = 'speaking';
		else if (this.server === 'speaking' && !this.gate.open) this.status = 'listening';
		else if (this.server !== 'listening') this.status = this.server;
		else if (this.awaitingReply) this.status = 'thinking';
		else this.status = 'listening';
		this.freshenMic();
	}

	private endAwait() {
		this.awaitingReply = false;
		if (this.replyTimer) clearTimeout(this.replyTimer);
		this.replyTimer = null;
	}

	private send(msg: VoiceClientMsg) {
		const data = JSON.stringify(msg);
		const speech = SPEECH_MSGS.has(msg.type);
		if (speech) this.remember(data, msg.type === 'utterance_end');
		if (this.socket?.readyState === 1 && !(speech && this.resuming)) this.push(this.socket, data);
	}

	private push(sock: SocketLike, data: string | ArrayBuffer) {
		sock.send(data);
		if (typeof data !== 'string') this.sentBytes += data.byteLength;
	}

	private sendBinary(buf: ArrayBuffer, last: boolean) {
		this.remember(buf, last);
		if (this.socket?.readyState === 1 && !this.resuming) this.push(this.socket, buf);
	}

	private remember(data: string | ArrayBuffer, last: boolean) {
		let u = this.undelivered.at(-1);
		if (!u || u.over) {
			// Alone, these say nothing worth repeating, but for whom an answer is.
			if (typeof data === 'string' && !last && !/^{"type":"(part|quiet)"/.test(data)) {
				if (data.includes('"speech_start"')) this.opening = data.includes('"to"') ? data : null;
				else if (data.includes('"speech_drop"')) this.opening = null;
				return;
			}
			u = { messages: this.opening ? [this.opening] : [], bytes: 0, over: false };
			this.opening = null;
			this.undelivered.push(u);
		}
		u.messages.push(data);
		u.over = last;
		if (last && this.unsure) u.unsure = true;
		if (typeof data !== 'string') u.bytes += data.byteLength;
		let bytes = this.undelivered.reduce((n, { bytes }) => n + bytes, 0);
		while (bytes > BACKLOG_BYTES && this.undelivered.length > 1) {
			bytes -= this.undelivered[0].bytes;
			this.dealtOff(1);
			this.dealt++;
			if (!this.retry) this.delivered++;
		}
		if (last) this.tellWriting();
	}

	private fail(message: string) {
		if (this.opened) this.unsent();
		this.error = message;
		this.teardown();
		this.status = 'error';
	}

	private teardown() {
		this.hushUp();
		const unheard = this.up.clear();
		if (unheard.length) this.deps.unheard?.(unheard);
		this.upLines.clear();
		this.picked = null;
		this.loseQuestion();
		this.send({ type: 'end' });
		const sock = this.socket;
		this.socket = null;
		if (sock?.readyState !== 1 && this.answers && !this.ended) this.farewell();
		this.ended = true;
		if (sock) this.drop(sock);
		this.run++;
		this.micRun++;
		if (this.retry) clearTimeout(this.retry.timer);
		this.retry = null;
		this.resuming = false;
		if (this.clock) clearInterval(this.clock);
		this.clock = null;
		this.micSettled();
		this.micAskedAt = this.micRetryAt = null;
		this.hadMic = this.owesOn = false;
		this.owedCut = null;
		this.vad?.destroy();
		this.vad = null;
		this.staleMic = false;
		this.suspect = false;
		this.chunker.cancel();
		this.clearEcho();
		this.endTrail();
		this.room = null;
		this.hiss = null;
		this.guard = null;
		this.chunker.setLivePartMs(null);
		this.chunker.setMinPartMs(null);
		this.undelivered = [];
		this.tellWriting();
		this.addressee = null;
		this.opening = null;
		this.delivered = 0;
		this.paused = false;
		this.endAwait();
		this.server = 'off';
		this.cutOff();
		this.deps.words?.stop();
		this.wordedAt = 0;
		this.held = false;
		this.gate.reset();
		this.deps.tones?.release();
		this.releaseWakeLock?.();
		this.releaseWakeLock = null;
		this.level = 0;
		this.muted = false;
		this.asleep = false;
		this.notHeard();
		this.hearing = false;
	}
}
