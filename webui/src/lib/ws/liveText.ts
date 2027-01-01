import type { AgentEvent } from '@bindings/AgentEvent';
import { KeyedListeners } from './frames';

/** An answer the model is still writing. */
export type Draft = {
	id: string;
	text: string;
	ts: number;
	/** Its finished message has come and may take a moment to reach the view. */
	done?: boolean;
	/** The turn is over; the finished message of a long answer comes after that. */
	ended?: boolean;
	/** Nothing came for long: out of sight until more does. */
	stale?: boolean;
	/** The connection broke: what comes next may be all of it again. */
	cut?: boolean;
};

/** Names a finished message to the view that drew its draft. */
export const finishedKey = (ts: number, text: string) => `${ts}:${text}`;

/** One paint of a long answer costs its whole markdown, so pieces are gathered. */
const PAINT_MS = 60;
/** Nothing more came and no finished message either: the answer was broken off. */
const STALE_MS = 30_000;
/** A view that comes back within this keeps the answer under way; the server
 * forgets it with the watch. */
const LINGER_MS = 3_000;
/** Enough of a text's start to know it again. */
const SAME_START = 40;
/** For the finished message to come and be drawn. */
const DONE_MS = 2_000;

const squash = (s: string) => s.replace(/\s+/g, '');
const requestOf = (item: string) => item.slice(0, item.lastIndexOf(':'));

/** Whether `ev` is an answer's finished text, as the view shows it. */
function finishedText(ev: AgentEvent): string | null {
	if (ev.type !== 'text' || ev.kind || ev.meta || !ev.content.trim()) return null;
	return ev.content.startsWith('▷ User:') ? null : ev.content;
}

function endsTurn(ev: AgentEvent): boolean {
	if (ev.type === 'turn_end' || ev.type === 'context_reset') return true;
	return ev.type === 'text' && ev.kind === 'turn_annotation' && ev.content.startsWith('turn_duration');
}

/** The answers under way of one session, oldest first. */
export class Drafts {
	items: Draft[] = [];
	/** Finished ones: what still comes of them is in the finished message. */
	private gone = new Set<string>();
	/** The draft each finished message was, so the view can keep its element. */
	readonly was = new Map<string, string>();

	add(id: string, delta: string, now: number): boolean {
		if (!delta || this.gone.has(id)) return false;
		const at = this.items.findIndex((d) => d.id === id);
		if (at >= 0) {
			const { text, ts, done, ended, cut } = this.items[at];
			if (done) return false;
			// A new connection is told the whole text so far, where the server has it.
			const again = cut && delta.startsWith(text.slice(0, SAME_START));
			this.items = this.items.with(at, { id, text: again ? delta : text + delta, ts, ...(ended && { ended }) });
			return true;
		}
		// A new request writes the answer of a broken one again.
		this.drop(this.items.filter((d) => requestOf(d.id) !== requestOf(id)));
		this.items = [...this.items, { id, text: delta, ts: now }];
		return true;
	}

	/** Takes out what `ev` finishes; `false` when nothing changed. */
	settle(ev: AgentEvent): boolean {
		const open = this.items.filter((d) => !d.done);
		if (!open.length) return false;
		if (endsTurn(ev)) {
			this.items = this.items.map((d) => ({ ...d, ended: true }));
			return true;
		}
		const text = finishedText(ev);
		if (text === null) return false;
		const whole = squash(text);
		// Blocks finish in order. A text masked otherwise is still the oldest one's.
		const at = Math.max(open.findIndex((d) => whole.startsWith(squash(d.text))), 0);
		this.drop(open.slice(0, at));
		const { id } = open[at];
		const ts = Number(ev.ts);
		this.items = this.items.map((d) => (d.id === id ? { id, text, ts, done: true } : d));
		this.was.set(finishedKey(ts, text), id);
		if (this.was.size > 50) this.was.delete(this.was.keys().next().value!);
		return true;
	}

	/** The finished messages have had their time to come and be drawn. */
	sweep(): boolean {
		const done = this.items.filter((d) => d.done || d.ended);
		this.drop(done);
		return done.length > 0;
	}

	/** The connection broke. */
	cut() {
		this.items = this.items.map((d) => (d.done ? d : { ...d, cut: true }));
	}

	/** Nothing came for long: an answer that was broken off, or one that goes on later. */
	hide() {
		this.items = this.items.map((d) => (d.done ? d : { ...d, stale: true }));
	}

	get shown(): Draft[] {
		return this.items.some((d) => d.stale) ? this.items.filter((d) => !d.stale) : this.items;
	}

	clear(): boolean {
		if (!this.items.length) return false;
		this.drop(this.items);
		return true;
	}

	private drop(done: Draft[]) {
		if (!done.length) return;
		for (const d of done) this.gone.add(d.id);
		this.items = this.items.filter((d) => !this.gone.has(d.id));
		for (const id of this.gone) {
			if (this.gone.size <= 50) break;
			this.gone.delete(id);
		}
	}
}

type Watched = {
	drafts: Drafts;
	views: number;
	paint: ReturnType<typeof setTimeout> | null;
	stale: ReturnType<typeof setTimeout> | null;
	done: ReturnType<typeof setTimeout> | null;
	linger: ReturnType<typeof setTimeout> | null;
};

/** The answers under way of the sessions a view of this page shows. */
export class LiveTexts {
	private watched = new Map<string, Watched>();
	private cbs = new KeyedListeners<Draft[]>();

	constructor(private watch: (session: string, on: boolean) => void) {}

	/** Follows `session`'s answers until the returned function is called. */
	on(session: string, cb: (drafts: Draft[]) => void): () => void {
		let w = this.watched.get(session);
		if (!w) {
			w = { drafts: new Drafts(), views: 0, paint: null, stale: null, done: null, linger: null };
			this.watched.set(session, w);
			this.watch(session, true);
		}
		const mine = w;
		mine.views++;
		if (mine.linger) clearTimeout(mine.linger);
		mine.linger = null;
		const off = this.cbs.add(session, cb);
		cb(mine.drafts.shown);
		return () => {
			off();
			if (--mine.views > 0) return;
			mine.linger = setTimeout(() => {
				this.stop(mine);
				this.watched.delete(session);
				this.watch(session, false);
			}, LINGER_MS);
		};
	}

	/** The server forgot the watches with the last connection. */
	rewatch() {
		for (const [session, w] of this.watched) {
			w.drafts.cut();
			this.watch(session, true);
		}
	}

	delta(session: string, item: string, delta: string) {
		const w = this.watched.get(session);
		if (!w?.drafts.add(item, delta, Date.now())) return;
		if (w.stale) clearTimeout(w.stale);
		w.stale = setTimeout(() => {
			w.drafts.hide();
			this.show(session, w);
		}, STALE_MS);
		w.paint ??= setTimeout(() => this.show(session, w), PAINT_MS);
	}

	/** At once, so the finished message and its draft never stand side by side. */
	settle(session: string, ev: AgentEvent) {
		const w = this.watched.get(session);
		if (!w?.drafts.settle(ev)) return;
		this.show(session, w);
		if (w.done) clearTimeout(w.done);
		w.done = setTimeout(() => {
			if (w.drafts.sweep()) this.show(session, w);
		}, DONE_MS);
	}

	/** The draft a finished message was drawn as. */
	was(session: string, ts: number, text: string): string | undefined {
		return this.watched.get(session)?.drafts.was.get(finishedKey(ts, text));
	}

	end(session: string) {
		const w = this.watched.get(session);
		if (w?.drafts.clear()) this.show(session, w);
	}

	private show(session: string, w: Watched) {
		if (w.paint) clearTimeout(w.paint);
		w.paint = null;
		this.cbs.emit(session, w.drafts.shown);
	}

	private stop(w: Watched) {
		for (const t of [w.paint, w.stale, w.done, w.linger]) if (t) clearTimeout(t);
	}
}
