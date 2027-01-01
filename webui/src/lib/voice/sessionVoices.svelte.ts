import type { SessionListItem } from '@bindings/SessionListItem';
import type { VoiceOverride } from '@bindings/VoiceOverride';
import { settings } from '#lib/settings.svelte.ts';

/** Where a session's voice and speed come from. */
export type VoiceSource = 'session' | 'folder' | 'default';
/** `null` leaves it to the user's settings. */
export type Spoken = VoiceOverride & { from: VoiceSource };

const NONE: Spoken = { voice: null, speed: null, from: 'default' };
const folderOf = (s: Pick<SessionListItem, 'machine_id' | 'working_dir'>) => `${s.machine_id}:${s.working_dir}`;

/** What each session speaks with: its own pick, else the last one in its
 *  folder, else the user's, else the instance's. */
export class SessionVoices {
	open = $state.raw<readonly SessionListItem[]>([]);
	/** Picks on their way to the server: they count at once. */
	#asked = $state.raw<Readonly<Record<string, VoiceOverride>>>({});
	#last: Promise<unknown> = Promise.resolve();

	/** `stored` is for a session that may be missing from the open ones. */
	override(id: string, stored?: VoiceOverride | null): VoiceOverride | null {
		return this.#asked[id] ?? stored ?? this.open.find((s) => s.id === id)?.voice_override ?? null;
	}

	/** The one answer for the start dialog, the voice menu, the bubble and the player. */
	resolve(id: string, stored?: VoiceOverride | null): Spoken {
		const over = this.override(id, stored);
		const call = settings.voice.sessions.find((s) => s.id === id);
		const voice = over?.voice ?? (this.#asked[id] ? null : (call?.voice ?? null));
		if (voice || over?.speed) return { voice, speed: over?.speed ?? null, from: 'session' };
		// In a call the default was picked: another session of the folder does not change it.
		if (call || this.#asked[id]) return NONE;
		const row = this.open.find((s) => s.id === id);
		const last = row && settings.voice.folders[folderOf(row)];
		return last ? { ...last, from: 'folder' } : NONE;
	}

	/** Undefined where the user's voice speaks. */
	own(id: string, stored?: VoiceOverride | null): string | undefined {
		return this.resolve(id, stored).voice ?? undefined;
	}

	voice(id: string, stored?: VoiceOverride | null): string | undefined {
		return this.own(id, stored) ?? settings.voice.voice;
	}

	/** The session's own speed, else the user's. */
	speed(id: string, stored?: VoiceOverride | null): number {
		return this.resolve(id, stored).speed ?? settings.voice.speed;
	}

	/** A pick replaces the voice the session was named with. */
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

	/** What the next session of the folder starts with. */
	keepForFolder(id: string, { voice, speed }: VoiceOverride) {
		const row = this.open.find((s) => s.id === id);
		if (!row) return;
		const { [folderOf(row)]: _, ...rest } = settings.voice.folders;
		settings.setVoice({ folders: voice || speed ? { ...rest, [folderOf(row)]: { voice, speed } } : rest });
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
