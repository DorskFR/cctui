import type { AgentEvent } from '@bindings/AgentEvent';
import type { Notification } from '@bindings/Notification';
import { splitInjected } from '../injected';
import { turnIdOf, userWordsKey } from './frames';

/** What the voice socket says of a message that left for a session. */
export interface Handed {
	session_id: string;
	turn_id: string;
	text: string;
	/** A follow-up that is starting has it as its instruction. */
	instruction?: boolean;
}

export interface SpokenHost {
	/** What is known of the session, up to now: an echo is put after it. Nothing
	 * where no view keeps it current. */
	known(session: string): readonly AgentEvent[];
	show(session: string, echo: AgentEvent): void;
	/** `lost`: the message goes nowhere. */
	hide(session: string, echo: AgentEvent, lost: boolean): void;
	/** It is on its way, or no longer. */
	sending(session: string, ts: number, on: boolean): void;
	/** Streams the session's events, view or no view. */
	follow(session: string): void;
	unfollow(session: string): void;
	/** Takes words out of the message field, if they stand there as they were put. */
	takeBack(session: string, words: string): void;
}

interface Echo {
	session: string;
	ev: AgentEvent;
	instruction: boolean;
	timer: ReturnType<typeof setTimeout>;
}

/** A message given up, whose words are in the message field again. */
interface Returned {
	turn: string;
	session: string;
	words: string;
	at: number;
}

/** The server gives a message up before this. */
export const ECHO_MS = 70 * 60_000;
/** How long the session of a message given up is watched for it. */
export const LATE_MS = 15 * 60_000;
const RETURNED_MS = 24 * 60 * 60_000;
const RETURNED_KEPT = 20;
const TURNS_KEPT = 200;
const STORE = 'cctui_voice_returned';
const NOTICE = 'voice_undelivered:';

function readReturned(): Returned[] {
	try {
		const all: unknown = JSON.parse(localStorage.getItem(STORE) ?? '[]');
		return Array.isArray(all) ? all.filter((r) => Date.now() - r.at < RETURNED_MS) : [];
	} catch {
		return [];
	}
}

function writeReturned(all: Returned[]) {
	try {
		if (all.length) localStorage.setItem(STORE, JSON.stringify(all.slice(-RETURNED_KEPT)));
		else localStorage.removeItem(STORE);
	} catch {
		/* quota / blocked storage */
	}
}

class Turns {
	private ids = new Set<string>();
	add(id: string) {
		this.ids.add(id);
		if (this.ids.size > TURNS_KEPT) this.ids.delete(this.ids.values().next().value as string);
	}
	has = (id: string) => this.ids.has(id);
}

/** The messages spoken in this page's calls, from when they leave until their
 * stored row is there. Each is shown once, whichever socket tells what first. */
export class SpokenEchoes {
	private echoes = new Map<string, Echo>();
	/** Stored, or taken over by a follow-up. */
	private over = new Turns();
	private received = new Turns();
	private late = new Map<string, { session: string; timer: ReturnType<typeof setTimeout> }>();
	private lastTs = 0;

	constructor(private host: SpokenHost) {}

	handed({ session_id: session, turn_id: turn, text, instruction = false }: Handed) {
		if (this.echoes.has(turn) || this.over.has(turn) || this.isReturned(turn)) return;
		const known = this.host.known(session);
		if (known.some((e) => turnIdOf(e) === turn)) return this.over.add(turn);
		this.show(turn, session, text, instruction, known);
	}

	/** The machine of `session` has it. */
	arrived(turn: string, session?: string) {
		this.received.add(turn);
		const echo = this.echoes.get(turn);
		if (!echo) return;
		if (session && session !== echo.session && !echo.instruction) this.move(turn, echo, session);
		else this.host.sending(echo.session, echo.ev.ts, false);
	}

	/** False when it is known to have arrived: its words are not to come back. */
	lost(turn: string, session: string, words: string): boolean {
		if (this.over.has(turn)) return false;
		if (this.isReturned(turn)) return true;
		const echo = this.echoes.get(turn);
		if (echo) this.drop(turn, echo, true);
		writeReturned([...readReturned(), { turn, session, words, at: Date.now() }]);
		this.host.follow(session);
		this.late.set(turn, { session, timer: setTimeout(() => this.stopWaiting(turn), LATE_MS) });
		return true;
	}

	/** The server has given a message up, perhaps after the call. */
	notice(n: Pick<Notification, 'collapse_key' | 'session_id' | 'body'>): string | null {
		if (!n.collapse_key?.startsWith(NOTICE) || !n.session_id || !n.body) return null;
		return this.lost(n.collapse_key.slice(NOTICE.length), n.session_id, n.body) ? n.session_id : null;
	}

	/** `to` goes on for `from`, with what was said to it and has not arrived. */
	followed(from: string, to: string) {
		for (const [turn, echo] of [...this.echoes]) {
			if (echo.session !== from) continue;
			if (echo.instruction) this.settle(turn, echo);
			else this.move(turn, echo, to);
		}
	}

	/** A new event of the session, and the echo it took the place of. */
	row(session: string, ev: AgentEvent, echo: AgentEvent | null) {
		const turn = echo && turnIdOf(echo);
		const own = turn ? this.echoes.get(turn) : undefined;
		if (turn && own) {
			this.over.add(turn);
			this.release(turn, own);
		}
		const words = userWordsKey(ev);
		if (words === null) return;
		const id = turnIdOf(ev);
		// With an echo of its own still there, the id is on another message's row.
		if (id && !this.echoes.has(id)) this.over.add(id);
		const says = (r: Returned) => userWordsKey({ type: 'reply', content: r.words, ts: 0 }) === words;
		const back = readReturned().find(
			(r) => r.session === session && (id ? r.turn === id : this.late.has(r.turn) && says(r))
		);
		if (back) this.arrivedLate(back);
	}

	/** What a view has read of the session: rows may have come while nothing
	 * was streamed. */
	history(session: string, events: readonly AgentEvent[]) {
		const echoes = [...this.echoes].filter(([, e]) => e.session === session);
		const returned = readReturned().filter((r) => r.session === session);
		if (!echoes.length && !returned.length) return;
		const turns = new Set(events.map(turnIdOf));
		for (const [turn, echo] of echoes) if (turns.has(turn)) this.settle(turn, echo);
		for (const r of returned) if (turns.has(r.turn)) this.arrivedLate(r);
	}

	/** The person signs out. */
	forgetAll() {
		for (const [turn, echo] of [...this.echoes]) this.drop(turn, echo, true);
		for (const turn of [...this.late.keys()]) this.stopWaiting(turn);
		writeReturned([]);
	}

	private isReturned(turn: string): boolean {
		return readReturned().some((r) => r.turn === turn);
	}

	private show(turn: string, session: string, content: string, instruction: boolean, known: readonly AgentEvent[]) {
		const newest = known.reduce((ts, e) => Math.max(ts, e.ts), this.lastTs);
		this.lastTs = Math.max(Date.now(), newest + 1);
		const seq = known.reduce((n, e) => Math.max(n, e.seq ?? 0), 0);
		const ev: AgentEvent = { type: 'reply', content, ts: this.lastTs, turn_id: turn, ...(seq && { seq: seq + 1 }) };
		const timer = setTimeout(() => {
			const echo = this.echoes.get(turn);
			if (echo) this.drop(turn, echo, false);
		}, ECHO_MS);
		this.echoes.set(turn, { session, ev, instruction, timer });
		if (!this.received.has(turn)) this.host.sending(session, ev.ts, true);
		this.host.show(session, ev);
		this.host.follow(session);
	}

	private move(turn: string, echo: Echo, to: string) {
		this.drop(turn, echo, false);
		const { ev } = echo;
		if (ev.type === 'reply') this.handed({ session_id: to, turn_id: turn, text: ev.content });
	}

	private settle(turn: string, echo: Echo) {
		this.over.add(turn);
		this.drop(turn, echo, false);
	}

	private drop(turn: string, echo: Echo, lost: boolean) {
		this.host.hide(echo.session, echo.ev, lost);
		this.release(turn, echo);
	}

	/** Its echo is gone from the view. */
	private release(turn: string, echo: Echo) {
		clearTimeout(echo.timer);
		this.echoes.delete(turn);
		this.host.sending(echo.session, echo.ev.ts, false);
		this.host.unfollow(echo.session);
	}

	private arrivedLate({ turn, session, words }: Returned) {
		this.over.add(turn);
		writeReturned(readReturned().filter((r) => r.turn !== turn));
		this.stopWaiting(turn);
		this.host.takeBack(session, words);
	}

	private stopWaiting(turn: string) {
		const waiting = this.late.get(turn);
		if (!waiting) return;
		clearTimeout(waiting.timer);
		this.late.delete(turn);
		this.host.unfollow(waiting.session);
	}
}

/** Whether a prompt was spoken in a call. */
export function isSpoken(prompt: string): boolean {
	return splitInjected(prompt).blocks.some((b) => b.attrs.voice === 'spoken');
}
