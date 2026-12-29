/** What the sessions of a call want to say, and which one may say it now. Only
 *  the page knows when nobody talks: it says so with `free`, and this decides. */

/** Silence before a session speaks up. */
export const QUIET_MS = 3000;
/** How long after it has spoken the user's next words are an answer to it. */
export const REPLY_MS = 6000;
/** From the sound that announces it to its first word, at least. */
export const CUE_MS = 600;
/** A server that says nothing by then will not. */
export const LOST_MS = 15_000;

export interface Queued {
	id: string;
	session: string;
	text: string;
	/** The user is needed: goes before what is only news. */
	urgent: boolean;
	/** What the session queued before is outdated. */
	replaces: boolean;
}

export interface Turn {
	session: string;
	lines: readonly string[];
}

interface Waiting {
	session: string;
	lines: string[];
	urgent: boolean;
	at: number;
}

/** The sentences of `text`, each said in one go. */
export function sentences(text: string): string[] {
	return text
		.split(/(?<=[.!?…])\s+|\n+/)
		.map((s) => s.trim())
		.filter(Boolean);
}

export class SpeakUp {
	private queue: Waiting[] = [];
	private readonly seen = new Set<string>();
	/** The one that speaks; `lines` are those not heard yet. */
	private turn: (Waiting & { said: number; since: number; outdated: boolean }) | null = null;
	private quietSince: number | null = null;
	private spoke: { session: string; until: number } | null = null;

	get speaking(): string | null {
		return this.turn?.session ?? null;
	}

	/** Who has something to say, in the order they would. */
	get sessions(): string[] {
		return this.queue.map((w) => w.session);
	}

	has(id: string): boolean {
		return this.seen.has(id);
	}

	add(msg: Queued, now: number) {
		if (this.seen.has(msg.id)) return;
		this.seen.add(msg.id);
		if (msg.replaces) {
			this.queue = this.queue.filter((w) => w.session !== msg.session);
			if (this.turn?.session === msg.session) this.turn.outdated = true;
		}
		this.put({ session: msg.session, lines: sentences(msg.text), urgent: msg.urgent, at: now });
	}

	/** Joins what the same session has waiting already. */
	private put(next: Waiting) {
		if (!next.lines.length) return;
		const have = this.queue.find((w) => w.session === next.session);
		if (have) {
			have.lines = next.at < have.at ? [...next.lines, ...have.lines] : [...have.lines, ...next.lines];
			have.urgent ||= next.urgent;
			have.at = Math.min(have.at, next.at);
		} else this.queue.push(next);
		this.queue.sort((a, b) => Number(b.urgent) - Number(a.urgent) || a.at - b.at);
	}

	/** Its voice sounds. */
	alive(now: number) {
		if (this.turn) this.turn.since = now;
	}

	/** Nothing is heard of the one that speaks: it is to be given up. */
	lost(now: number): boolean {
		return !!this.turn && now - this.turn.since >= LOST_MS;
	}

	/** Call often. `free`: nobody talks, is being heard or works on an answer. */
	due(free: boolean, now: number): Turn | null {
		if (!free || this.turn) {
			this.quietSince = null;
			return null;
		}
		this.quietSince ??= now;
		if (!this.queue.length || now - this.quietSince < QUIET_MS) return null;
		return this.take(this.queue[0].session, now);
	}

	/** The user asked for this one: no need to wait. */
	take(session: string, now: number): Turn | null {
		const next = this.queue.find((w) => w.session === session);
		if (!next || this.turn) return null;
		this.queue = this.queue.filter((w) => w !== next);
		this.turn = { ...next, said: 0, since: now, outdated: false };
		this.quietSince = null;
		this.spoke = null;
		return { session, lines: [...next.lines] };
	}

	/** The first `said` lines of the turn were heard to their end. */
	heard(said: number, now: number) {
		const { turn } = this;
		if (!turn) return;
		turn.lines.splice(0, said - turn.said);
		turn.said = Math.max(turn.said, said);
		turn.since = now;
		if (turn.lines.length) return;
		this.turn = null;
		this.spoke = { session: turn.session, until: now + REPLY_MS };
	}

	/** At once. What was not said yet, the sentence cut included, waits again. */
	stop() {
		const { turn } = this;
		this.turn = null;
		this.quietSince = null;
		if (turn && !turn.outdated) this.put({ session: turn.session, lines: turn.lines, urgent: turn.urgent, at: turn.at });
	}

	/** It cannot be said aloud: not tried again. Whose words went unheard, if
	 *  they still count. */
	giveUp(): string | null {
		const { turn } = this;
		this.turn = null;
		this.quietSince = null;
		return turn && !turn.outdated ? turn.session : null;
	}

	/** The user wants none of it read, nor what waits. */
	drop() {
		this.turn = null;
		this.queue = [];
		this.quietSince = null;
	}

	/** Whom words that begin now answer, if not the one the talk is with. */
	answers(now: number): string | null {
		return this.spoke && now < this.spoke.until ? this.spoke.session : null;
	}

	/** The talk moved: nothing answers the last one any more. */
	moved() {
		this.spoke = null;
	}

	renamed(from: string, to: string) {
		for (const w of [...this.queue, this.turn, this.spoke]) if (w?.session === from) w.session = to;
	}

	/** Only these are in the call. */
	keep(sessions: readonly string[]) {
		this.queue = this.queue.filter((w) => sessions.includes(w.session));
	}

	/** Another device goes on: what is left for it to say. */
	leave(): { id: string; session: string; text: string; urgent: boolean }[] {
		this.stop();
		const left = this.queue.map(({ session, lines, urgent, at }) => ({
			id: `${session}:${at}`,
			session,
			text: lines.join(' '),
			urgent
		}));
		this.clear();
		return left;
	}

	/** The call is over: whose words nobody heard. */
	clear(): string[] {
		this.stop();
		const left = this.sessions;
		this.queue = [];
		this.seen.clear();
		this.spoke = null;
		return left;
	}
}
