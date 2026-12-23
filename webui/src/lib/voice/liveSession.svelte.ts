/** The app's one live voice conversation. It belongs to no pane: opening,
 *  switching or closing a session leaves it running, and only its own controls
 *  (or starting it in another session) end it. */
import { settings } from '#lib/settings.svelte.ts';
import { LiveVoice, type LiveStatus } from './liveVoice.svelte.ts';
import { ttsMime } from './mime.ts';
import { isDictating, isPlayingAloud } from './playback.ts';
import { SpeechPlayer } from './player.ts';
import { TonePlayer } from './tones.ts';
import { acquireWakeLock } from './wakeLock.ts';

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
	/** The audio format the server speaks in. */
	format = 'opus';
	readonly voice: LiveVoice;

	constructor(voice?: LiveVoice) {
		this.voice =
			voice ??
			new LiveVoice({
				connect: (url) => new WebSocket(url),
				vad: (cb, opts) => import('./vad.ts').then((mod) => mod.createVad(cb, opts, settings.voice.micId)),
				player: new SpeechPlayer({
					mime: () => ttsMime(this.format),
					speed: () => settings.voice.speed,
					speaker: () => settings.voice.speakerId
				}),
				tones: new TonePlayer(() => settings.voice.speakerId),
				wakeLock: acquireWakeLock,
				playingElsewhere: () => isPlayingAloud() || isDictating(),
				prefs: () => settings.voice,
				moved: (id, name) => {
					this.sessionId = id;
					this.sessionName = name;
				}
			});
	}

	get active(): boolean {
		return this.voice.active;
	}

	isFor(id: string): boolean {
		return this.active && this.sessionId === id;
	}

	get state(): LiveSessionState {
		return {
			active: this.active,
			status: this.voice.status,
			muted: this.voice.muted,
			sessionId: this.active ? this.sessionId : null,
			sessionName: this.active ? this.sessionName : ''
		};
	}

	/** Must run from a user gesture. Live voice in another session ends first,
	 *  what was said there still being delivered. */
	start(id: string, name: string) {
		if (this.isFor(id)) return;
		if (this.active) this.voice.finish();
		this.sessionId = id;
		this.sessionName = name;
		void this.voice.start(id);
	}

	/** The session was renamed. */
	rename(name: string) {
		if (this.active) this.sessionName = name;
	}

	/** `keep` delivers what was just said. */
	end(keep = false) {
		if (keep) this.voice.finish();
		else this.voice.stop();
	}

	command(name: unknown) {
		if (name === 'sync') {
			this.voice.reconnect();
			this.publish();
		} else if (!this.active) return;
		else if (name === 'mute' || name === 'unmute') this.voice.setMuted(name === 'mute');
		else if (name === 'stop') this.end();
	}

	publish(state: LiveSessionState = this.state) {
		window.dispatchEvent(new CustomEvent(LIVE_STATE_EVENT, { detail: state }));
	}
}

export const liveSession = new LiveSession();
