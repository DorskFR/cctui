import type { AgentEvent } from '@bindings/AgentEvent';
import { BoundedEventBuffer, KeyedListeners, turnIdOf, userMsgKey } from './frames';

export type StreamCb = (ev: AgentEvent) => void;

/** Ids remembered per session: far more than can wait at once. */
const SENT_KEPT = 100;

/** Per-session live event buffers and optimistic echoes, with their stream
 * listeners. Not reactive. */
export class SessionStreams {
	/** per-session event buffer (seed for late subscribers); not reactive */
	private buffer = new Map<string, BoundedEventBuffer>();
	/**
	 * Optimistic `reply` echoes the user just sent, kept here (NOT only in the
	 * component) so they survive a resubscribe/reconnect that rebuilds the
	 * drawer's local `live` from `bufferedEvents()`. A focus/reconnect-driven
	 * resub must not wipe them before the server echo arrives. Reconciled
	 * (dropped) once the server echoes the reply or the persisted `▷ User:`
	 * text form arrives. Not reactive.
	 */
	private optimistic = new Map<string, AgentEvent[]>();
	/** What this page sent under each turn id, newest last: an echo may carry the id of another
	 * message, as the daemon stamps every user line with its newest one. */
	private sent = new Map<string, Map<string, string | null>>();
	private streamCbs = new KeyedListeners<AgentEvent>();

	appendEvent(id: string, ev: AgentEvent) {
		// Defense-in-depth against duplicate live delivery: drop an
		// event whose full identity — including the daemon `ts` — already sits
		// in the buffer. A leaked/replayed duplicate carries the SAME daemon ts,
		// whereas a legitimately-repeated identical tool call within a turn gets
		// a DIFFERENT ts, so within-turn repeats are preserved. It comes first: a
		// duplicate confirms no second message.
		if (!this.bufFor(id).push(ev)) return;
		// An incoming user-message event (server reply echo or the persisted
		// `▷ User:` text form) confirms an optimistic reply — drop it from the
		// pending store so it isn't re-seeded as a stale duplicate on resub.
		const turnId = turnIdOf(ev);
		const key = userMsgKey(ev);
		if (turnId !== null || key !== null) {
			const opt = this.optimistic.get(id);
			if (opt) {
				// By identity when the id is one of this page's, unless the text is that of
				// another message it sent: then the oldest that waits with the text. A text
				// the page never sent was changed on the way, as with pictures.
				const sent = this.sent.get(id) ?? new Map<string, string | null>();
				const own = turnId !== null ? sent.get(turnId) : undefined;
				const known = own !== undefined && (own === key || key === null || ![...sent.values()].includes(key));
				const at = opt.findIndex((o) => (known ? turnIdOf(o) === turnId : key !== null && userMsgKey(o) === key));
				if (at >= 0) this.optimistic.set(id, opt.toSpliced(at, 1));
			}
		}
		this.streamCbs.emit(id, ev);
	}

	bufFor(id: string): BoundedEventBuffer {
		let buf = this.buffer.get(id);
		if (!buf) {
			buf = new BoundedEventBuffer();
			this.buffer.set(id, buf);
		}
		return buf;
	}

	/** Record an optimistic reply the user just sent. Survives resubscribe and
	 * is reconciled away once the server echoes it back. */
	recordOptimistic(id: string, ev: AgentEvent) {
		this.optimistic.set(id, [...(this.optimistic.get(id) ?? []), ev]);
		const turnId = turnIdOf(ev);
		if (turnId === null) return;
		const sent = this.sent.get(id) ?? new Map<string, string | null>();
		this.sent.set(id, sent.set(turnId, userMsgKey(ev)));
		if (sent.size > SENT_KEPT) sent.delete(sent.keys().next().value as string);
	}

	/** Drop a still-pending optimistic reply by its `ts`: used when
	 * the user edits a message that hasn't been acknowledged yet — the echo is
	 * pulled back into the composer, so it must stop being re-seeded on resub. */
	dropOptimistic(id: string, ts: number) {
		const opt = this.optimistic.get(id);
		if (opt) this.optimistic.set(id, opt.filter((o) => o.ts !== ts));
	}

	/** Snapshot of buffered events for a session (seed for a freshly-opened
	 * view), with any still-pending optimistic replies appended so a sent
	 * message survives a resubscribe until the server echoes it. */
	bufferedEvents(id: string): AgentEvent[] {
		return [...(this.buffer.get(id)?.list() ?? []), ...(this.optimistic.get(id) ?? [])];
	}

	/** Register a live-event listener for a session. Returns an unsubscribe fn. */
	onStream(id: string, cb: StreamCb): () => void {
		return this.streamCbs.add(id, cb);
	}
}
