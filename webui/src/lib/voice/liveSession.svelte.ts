/** The app's one live voice conversation. It belongs to no pane: opening,
 *  switching or closing a session leaves it running, and only its own controls
 *  (or starting it in another session) end it. */
import { apiFetch } from '#lib/api.ts';
import { apiBase } from '#lib/config.ts';
import { m } from '#lib/paraglide/messages.js';
import { auth } from '../auth.svelte';
import type { SessionListItem } from '@bindings/SessionListItem';
import { browserLabel } from '#lib/push.ts';
import { composerKey } from '#lib/drafts.ts';
import { dropFromDraft } from '#lib/promptAttachments.svelte.ts';
import { MAX_VOICE_CALLS, settings, type VoiceCall } from '#lib/settings.svelte.ts';
import { LiveVoice, type LiveStatus } from './liveVoice.svelte.ts';
import { routeToSpeaker } from './devices.ts';
import { ttsMime } from './mime.ts';
import { MuteWords } from './muteWords.ts';
import { aloudUntil, isDictating, isPlayingAloud } from './playback.ts';
import { echo } from './echo.svelte.ts';
import { SpokenFiles } from './spokenFiles.ts';
import { SpeechPlayer } from './player.ts';
import { TonePlayer } from './tones.ts';
import { ws } from '#lib/ws.svelte.ts';
import { sessionVoices } from './sessionVoices.svelte.ts';
import { inQuietHours } from './quietHours.ts';
import { remember, remembered } from './voiceName.ts';
import { VoiceTalk } from './voiceTalk.svelte.ts';
import { acquireWakeLock } from './wakeLock.ts';
import { silentOnNoise } from './whisper.ts';

/** What a native shell needs to keep the microphone alive; `active` holds
 *  through a mute, a reconnect and a move to another session. */
export interface LiveSessionState {
	active: boolean;
	status: LiveStatus;
	muted: boolean;
	sessionId: string | null;
	sessionName: string;
}

export const LIVE_STATE_EVENT = 'cctui:live-voice';
/** Takes `{ command: 'mute' | 'unmute' | 'stop' | 'sync' }`. `sync` answers with
 *  the state and checks the connection, which timers alone hardly do with the
 *  screen locked: send it every 10 s or so. */
export const LIVE_COMMAND_EVENT = 'cctui:live-voice-command';

export class LiveSession {
	sessionId = $state<string | null>(null);
	sessionName = $state('');
	/** The open sessions, for what the bubbles tell of theirs. */
	open = $state.raw<readonly SessionListItem[]>([]);
	/** Sessions in voice that are gone from the list, unless the server says they are open. */
	#shut = $state.raw<ReadonlySet<string>>(new Set());
	/** Is to be taken into voice, and asked for its short name first. */
	naming = $state<{ id: string; title: string } | null>(null);
	/** The audio format the server speaks in. */
	format = 'opus';
	readonly voice: LiveVoice;
	readonly #player = new SpeechPlayer({
		mime: () => ttsMime(this.format),
		speed: () => this.speed,
		speaker: () => settings.voice.speakerId
	});
	/** The voice is on another device, until it is started here again. */
	away = $state(false);
	onAway: ((device: string | null, back: () => void) => void) | null = null;
	/** The call was ended from another device. */
	onEndedFrom: ((device: string | null) => void) | null = null;
	/** A session was taken out of voice whose call, if any, runs on another device. */
	onLeft: ((sessionId: string) => void) | null = null;
	/** Voice is over and its last words could not be sent. */
	onNotSent: (() => void) | null = null;
	/** A message that had left did not reach its session. */
	onUndelivered: ((sessionId: string, text: string) => void) | null = null;
	/** The call ended before these could say what they had to. */
	onUnheard: ((names: string[], first: string) => void) | null = null;
	/** The bubble of the running call, as the settings last had it. */
	#shown: VoiceCall | null = null;
	/** How the microphone was last opened. */
	#opened = '';
	readonly talk = new VoiceTalk();

	/** The model that writes down what is said, as the server names it. */
	model = '';
	/** Counts the calls: each is told anew what is attached. */
	calls = $state(0);
	/** The sessions whose words are being written down, by call. */
	#writing = $state.raw<ReadonlyMap<string, string>>(new Map());
	/** What is attached in the message fields, for the next spoken message. */
	readonly files = new SpokenFiles((session, id, files) => this.voice.attach(session, id, files));

	constructor(voice?: LiveVoice) {
		this.files.forget = (session, files) => void dropFromDraft(composerKey(session), files);
		this.voice =
			voice ??
			new LiveVoice({
				connect: (url) => new WebSocket(url),
				signedIn: () => auth.isAuthed !== false,
				vad: (cb, opts) => {
					this.#opened = this.#mic;
					return import('./vad.ts').then((mod) => mod.createVad(cb, opts, settings.voice.micId));
				},
				player: this.#player,
				speed: () => this.speed,
				tones: new TonePlayer(() => settings.voice.speakerId),
				words: new MuteWords({
					text: (word) => (word === 'muted' ? m.voice_said_muted() : m.voice_said_unmuted()),
					make: async (text, voice, signal) => {
						const res = await apiFetch(`${apiBase()}/voice/speak`, {
							method: 'POST',
							headers: { 'content-type': 'application/json' },
							body: JSON.stringify({ text, summarize: false, ...(voice && { voice }) }),
							signal
						});
						if (!res.ok) throw new Error(`speech: ${res.status}`);
						return res.blob();
					},
					speed: () => this.speed,
					speaker: () => settings.voice.speakerId,
					route: routeToSpeaker
				}),
				wakeLock: acquireWakeLock,
				playingElsewhere: () => isPlayingAloud() || isDictating(),
				elsewhereUntil: aloudUntil,
				prefs: () => settings.voice,
				voiceOf: (id) => sessionVoices.own(id),
				silentOnNoise: () => silentOnNoise(this.model),
				quietHours: () => inQuietHours(settings.state.notifications.quiet_hours),
				device: browserLabel,
				left: (device, ended) => {
					const [id, name] = [this.sessionId, this.sessionName];
					this.talk.clear();
					if (ended) {
						// Its bubble went on the other device, and its name with it.
						if (this.#shown?.id === id) remember({ ...this.#shown });
						return this.onEndedFrom?.(device);
					}
					this.away = true;
					if (id) this.onAway?.(device, () => this.start(id, name));
				},
				notSent: () => this.onNotSent?.(),
				undelivered: (id, text, turn) => {
					if (!turn || ws.spokenLost(turn, id, text)) this.onUndelivered?.(id, text);
				},
				handed: (message) => ws.spokenHanded(message),
				received: (id, turn) => ws.spokenArrived(turn, id),
				writing: (call, id) => {
					const next = new Map(this.#writing);
					if (id) next.set(call, id);
					else next.delete(call);
					this.#writing = next;
				},
				unheard: (ids) => {
					const names = ids.map((id) => settings.voice.sessions.find((s) => s.id === id)?.name).filter((n) => !!n);
					if (names.length) this.onUnheard?.(names as string[], ids[0]);
				},
				talk: (event) => {
					if (event.type === 'superseded') {
						this.renewed(event.from, event.to);
						ws.spokenFollowed(event.from, event.to);
					}
					this.talk.on(event);
				},
				attached: (id) => this.files.gone(id),
				moved: (id, name) => {
					this.sessionId = id;
					this.sessionName = name;
				}
			});
	}

	get active(): boolean {
		return this.voice.active;
	}

	/** The person signed out. */
	forget() {
		this.voice.forget();
	}

	/** The speed of the line being played. */
	get speed(): number {
		const line = this.voice.sounding;
		return sessionVoices.speed(line?.session ?? this.sessionId ?? '');
	}

	paceChanged() {
		this.#player.paceChanged();
	}

	get #mic(): string {
		return `${echo.on} ${settings.voice.micId ?? ''}`;
	}

	micChanged() {
		if (this.active && this.#mic !== this.#opened) this.voice.micChanged();
	}

	/** What is said may go to this session. */
	reaches(id: string): boolean {
		return this.active && (this.sessionId === id || settings.voice.sessions.some((s) => s.id === id));
	}

	/** What was just said to this session is not in its conversation yet. */
	writes(id: string): boolean {
		return [...this.#writing.values()].includes(id);
	}

	/** The sessions in voice, and always the one that listens: another device may
	 *  have taken it out of the settings. */
	get bubbles(): readonly VoiceCall[] {
		const { sessions } = settings.voice;
		const id = this.active ? this.sessionId : null;
		const known = sessions.find((s) => s.id === id);
		if (known) this.#shown = known;
		if (!id || known) return sessions;
		return [...sessions, this.#shown?.id === id ? this.#shown : { id, name: this.sessionName, color: 0 }];
	}

	isFor(id: string): boolean {
		return this.active && this.sessionId === id;
	}

	get state(): LiveSessionState {
		return {
			active: this.active,
			status: this.voice.status,
			muted: this.voice.muted || !!this.voice.asleep,
			sessionId: this.active ? this.sessionId : null,
			sessionName: this.active ? this.sessionName : ''
		};
	}

	shut(id: string, is: boolean) {
		if (this.#shut.has(id) === is) return;
		const next = new Set(this.#shut);
		if (is) next.add(id);
		else next.delete(id);
		this.#shut = next;
	}

	/** One may talk with it. A running call shows until it has ended, or nobody
	 *  could mute it. */
	isOpen(id: string): boolean {
		return this.isFor(id) || !this.#shut.has(id);
	}

	/** Takes a session into voice that was in it before, under the name it had.
	 *  False when it has to be named. Must run from a user gesture. */
	rejoin(id: string, title: string): boolean {
		const { sessions } = settings.voice;
		if (!sessions.some((s) => s.id === id)) {
			const call = remembered(id, sessions.map((s) => s.name));
			if (!call || sessions.length >= MAX_VOICE_CALLS) return false;
			settings.setVoice({ sessions: [...sessions, call] });
		}
		this.start(id, title);
		return true;
	}

	/** Must run from a user gesture. Live voice in another session ends first,
	 *  what was said there still being delivered. */
	start(id: string, name: string) {
		if (this.isFor(id) || !this.isOpen(id)) return;
		this.away = false;
		if (this.active && this.voice.several && settings.voice.sessions.some((s) => s.id === id)) {
			this.voice.syncSessions();
			return this.voice.focus(id);
		}
		if (this.active) this.voice.finish();
		this.files.reset();
		this.calls++;
		this.talk.clear();
		this.sessionId = id;
		this.sessionName = name;
		void this.voice.start(id);
	}

	/** `to` took the place of `from`: its bubble stays. */
	renewed(from: string, to: string) {
		const { sessions } = settings.voice;
		if (!sessions.some((s) => s.id === from) || sessions.some((s) => s.id === to)) return;
		settings.setVoice({ sessions: sessions.map((s) => (s.id === from ? { ...s, id: to } : s)) });
	}

	/** Takes the session out of voice; the others stay. Returns what brings it
	 *  back, which must run from a user gesture. */
	leave(id: string, keep = true): () => void {
		const live = this.isFor(id);
		const { sessionName } = this;
		if (live) this.end(keep);
		else this.onLeft?.(id);
		if (!live && this.talk.session === id && this.talk.speech?.kind === 'speaks') this.voice.interrupt();
		const at = settings.voice.sessions.findIndex((s) => s.id === id);
		const call = settings.voice.sessions[at];
		if (call) remember({ ...call });
		settings.setVoice({ sessions: settings.voice.sessions.filter((s) => s.id !== id) });
		return () => {
			const { sessions } = settings.voice;
			if (call && !sessions.some((s) => s.id === id)) settings.setVoice({ sessions: sessions.toSpliced(at, 0, call) });
			if (live && !this.active) this.start(id, sessionName);
		};
	}

	/** The session was renamed. */
	rename(name: string) {
		if (this.active) this.sessionName = name;
	}

	/** `keep` delivers what was just said. */
	end(keep = false) {
		if (keep) this.voice.finish();
		else this.voice.stop();
		this.talk.clear();
	}

	command(name: unknown) {
		if (name === 'sync') {
			this.voice.reconnect();
			this.publish();
		} else if (!this.active) return;
		else if (name === 'mute' || name === 'unmute') this.voice.setMuted(name === 'mute');
		else if (name === 'stop' && this.sessionId) this.leave(this.sessionId);
	}

	publish(state: LiveSessionState = this.state) {
		window.dispatchEvent(new CustomEvent(LIVE_STATE_EVENT, { detail: state }));
	}
}

export const liveSession = new LiveSession();
