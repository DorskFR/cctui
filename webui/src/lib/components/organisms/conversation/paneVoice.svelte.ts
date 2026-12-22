import { untrack } from 'svelte';
import { useVoiceConfig } from '#lib/queries/index.ts';
import { settings } from '#lib/settings.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { errMessage } from '#lib/api.ts';
import { LiveVoice } from '#lib/voice/liveVoice.svelte.ts';
import { SpeechPlayer } from '#lib/voice/player.ts';
import { speakText } from '#lib/voice/speakLine.ts';
import { read, readAloud, summarizes, type ReadGesture } from '#lib/voice/readAloud.svelte.ts';
import { voiceCaps } from '#lib/voice/capabilities.ts';
import { isPlayingAloud } from '#lib/voice/playback.ts';
import { acquireWakeLock } from '#lib/voice/wakeLock.ts';
import { ttsMime } from '#lib/voice/mime.ts';
import type { Line } from './types';

/** Construct during component init: it reads query context and owns effects. */
export class PaneVoice {
	readonly #config = useVoiceConfig();
	readonly caps = $derived(voiceCaps(this.#config.data));
	readonly live: LiveVoice;
	readonly speakingKey = $derived(readAloud.pending ? null : readAloud.key);
	readonly #id: () => string;

	constructor(id: () => string) {
		this.#id = id;
		this.live = new LiveVoice({
			connect: (url) => new WebSocket(url),
			vad: (cb, opts) =>
				import('#lib/voice/vad.ts').then((mod) => mod.createVad(cb, opts, settings.voice.micId)),
			player: new SpeechPlayer({
				mime: () => ttsMime(this.#config.data?.tts_format ?? 'opus'),
				speed: () => settings.voice.speed,
				speaker: () => settings.voice.speakerId
			}),
			wakeLock: acquireWakeLock,
			playingElsewhere: isPlayingAloud,
			prefs: () => settings.voice
		});
		$effect(() => {
			void this.#id();
			return () => this.live.stop();
		});
		$effect(() => {
			if (this.live.error) toasts.error(this.live.error);
		});
		$effect(() => {
			this.live.setLanguage(settings.voice.language);
		});
		$effect(() => {
			const { mode } = settings.voice;
			if (mode !== 'mic') this.live.setWhisper(mode === 'whisper');
		});
		$effect(() => {
			if (!this.caps.live) untrack(() => this.live.stop());
		});
	}

	/** `keep` leaves without losing what was just said. */
	toggleLive = (keep = false) => {
		if (this.live.active) keep ? this.live.finish() : this.live.stop();
		else void this.live.start(this.#id());
	};

	speak = async (ln: Line, gesture: ReadGesture = 'tap') => {
		if (!ln.key || !ln.text) return;
		const { key, text } = ln;
		const opts = {
			quickFirst: settings.voice.summarizeLong,
			summarizes: summarizes(text, this.#config.data?.can_summarize === true)
		};
		try {
			await read(key, gesture, opts, (mode, onend) =>
				speakText(`${key}:${mode}`, text, {
					voice: settings.voice.voice,
					speed: settings.voice.speed,
					summarize: mode === 'quick',
					speaker: settings.voice.speakerId,
					onend
				})
			);
		} catch (e) {
			toasts.error(errMessage(e));
		}
	};
}
