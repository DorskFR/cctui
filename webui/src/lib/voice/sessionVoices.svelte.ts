import type { SessionListItem } from '@bindings/SessionListItem';
import type { VoiceOverride } from '@bindings/VoiceOverride';
import { settings, type VoiceSettings } from '#lib/settings.svelte.ts';

type Account = Pick<VoiceSettings, 'voice' | 'speed' | 'speeds'>;

/** The speed of a line: the session's own, else that of the voice, else the user's. */
export function speedOf(
	over: VoiceOverride | null,
	voice: string | undefined,
	account: Account
): number {
	return over?.speed ?? (voice ? account.speeds[voice] : undefined) ?? account.speed;
}

/** What each session speaks with: its own pick, else the voice it was named
 *  with, else the user's, else the instance's. */
export class SessionVoices {
	/** The instance's voice, spoken when nobody picked one. */
	instance = $state<string>();
	open = $state.raw<readonly SessionListItem[]>([]);
	/** Picks on their way to the server: they count at once. */
	#asked = $state.raw<Readonly<Record<string, VoiceOverride>>>({});
	#last: Promise<unknown> = Promise.resolve();

	/** `stored` is for a session that may be missing from the open ones. */
	override(id: string, stored?: VoiceOverride | null): VoiceOverride | null {
		return this.#asked[id] ?? stored ?? this.open.find((s) => s.id === id)?.voice_override ?? null;
	}

	/** Undefined where the user's voice speaks. */
	own(id: string, stored?: VoiceOverride | null): string | undefined {
		const picked = this.override(id, stored)?.voice ?? undefined;
		if (picked || this.#asked[id]) return picked;
		return settings.voice.sessions.find((s) => s.id === id)?.voice;
	}

	voice(id: string, stored?: VoiceOverride | null): string | undefined {
		return this.own(id, stored) ?? settings.voice.voice;
	}

	/** `spoken` is the voice a line really has, where that is known. */
	speed(id: string, stored?: VoiceOverride | null, spoken?: string): number {
		const voice = spoken ?? this.voice(id, stored) ?? this.instance;
		return speedOf(this.override(id, stored), voice, settings.voice);
	}

	/** Another voice starts at its own speed. A pick replaces the voice the
	 *  session was named with. */
	async pick(
		id: string,
		over: VoiceOverride,
		save: (over: VoiceOverride) => Promise<unknown>
	): Promise<void> {
		this.#asked = { ...this.#asked, [id]: over };
		const mine = this.#last.catch(() => {}).then(() => save(over));
		this.#last = mine;
		try {
			await mine;
			this.#forget(id, over.voice);
		} finally {
			if (this.#asked[id] === over) {
				const { [id]: _, ...rest } = this.#asked;
				this.#asked = rest;
			}
		}
	}

	/** Drops the voice the session was named with, unless it is the one picked. */
	#forget(id: string, picked: string | null) {
		const { sessions } = settings.voice;
		const named = sessions.find((s) => s.id === id)?.voice;
		if (!named || named === picked) return;
		settings.setVoice({
			sessions: sessions.map((s) => (s.id === id ? { id, name: s.name, color: s.color } : s))
		});
	}
}

export const sessionVoices = new SessionVoices();
