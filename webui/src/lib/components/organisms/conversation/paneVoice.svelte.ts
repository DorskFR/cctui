import { useVoiceConfig } from '#lib/queries/index.ts';
import { settings } from '#lib/settings.svelte.ts';
import { toasts } from '#lib/toast.svelte.ts';
import { errMessage } from '#lib/api.ts';
import { liveSession } from '#lib/voice/liveSession.svelte.ts';
import { sessionVoices } from '#lib/voice/sessionVoices.svelte.ts';
import { speakText } from '#lib/voice/speakLine.ts';
import { read, readAloud, summarizes, type ReadGesture } from '#lib/voice/readAloud.svelte.ts';
import { voiceCaps } from '#lib/voice/capabilities.ts';
import type { VoiceOverride } from '@bindings/VoiceOverride';
import type { Line } from './types';

/** Construct during component init: it reads query context. */
export class PaneVoice {
	readonly #id: () => string;
	readonly #name: () => string;
	readonly #override: () => VoiceOverride | null | undefined;
	readonly #config = useVoiceConfig();
	readonly caps = $derived(voiceCaps(this.#config.data));
	/** The app's live voice, when it is this session's. It outlives the pane. */
	readonly live = $derived.by(() => (liveSession.isFor(this.#id()) ? liveSession.voice : undefined));
	readonly speakingKey = $derived(readAloud.pending ? null : readAloud.key);
	/** What live voice says at this moment, when it is this session's words. */
	readonly sounding = $derived.by(() => {
		const said = this.live?.sounding;
		return said && said.session === this.#id() ? said.text : null;
	});

	constructor(
		id: () => string,
		name: () => string,
		override: () => VoiceOverride | null | undefined = () => null
	) {
		this.#id = id;
		this.#name = name;
		this.#override = override;
	}

	/** `keep` leaves without losing what was just said. */
	toggleLive = (keep = false) => {
		if (this.live) liveSession.end(keep);
		else if (settings.voice.sessions.some((s) => s.id === this.#id())) liveSession.start(this.#id(), this.#name());
		else liveSession.naming = { id: this.#id(), title: this.#name() };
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
					voice: sessionVoices.voice(this.#id(), this.#override()),
					speed: sessionVoices.speed(this.#id(), this.#override()),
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
