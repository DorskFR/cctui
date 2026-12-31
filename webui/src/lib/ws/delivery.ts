import type { SendFollowup } from '@bindings/SendFollowup';
import { unsent, type UnsentMessage } from './unsent';
import { newTurnId } from '../turnid';
import { KeyedListeners, type CommandOutcome, type MessageAck } from './frames';

/** How long to wait for the adapter's delivery result after the server acked
 *  the dispatch. Without one the message is not sent, only handed over: the
 *  server repeats it when the machine connects anew. */
const DELIVERY_ACK_TIMEOUT_MS = 20_000;
/** A machine may be away for long, and a message can wait in it for an answer
 *  to an open prompt. */
const HANDED_TIMEOUT_MS = 24 * 3600_000;
const UNCONFIRMED = 'the machine never confirmed that it arrived';

/** The daemon's words for picks whose prompt is no longer the open one
 *  (`ANSWERED_ALREADY` in cctui-proto). Sent again, they get the same answer. */
export const ANSWERED_ALREADY = 'this question was answered already';
/** The daemon's words for a message it may have given to the agent before it
 *  restarted. It takes that one no more: sending it again is a new message. */
const CUT_SHORT = 'the daemon restarted while it was delivering this message';
/** Picks of a prompt without an id, from a daemon that cannot tell a late one. */
const PICKED_OFFLINE =
	'not sent: there was no connection, and another question may be open by now. If yours still is, answer it again.';

/**
 * Per-session delivery state. A snapshot the drawer mirrors into
 * component-local `$state` (via `onDelivery`) so the red/Retry affordance and
 * the in-flight "sending…/retrying" tint render correctly — and, crucially,
 * SURVIVE the drawer being closed and reopened. The source of truth lives on
 * the singleton (not component `$state`), so a full unmount/remount does not
 * drop a failed send's status.
 * - `pending`: ts of sends in flight (awaiting ack) or waiting on a backoff.
 * - `retrying`: ts → auto-retry progress, for a "retrying (n/m)" hint.
 * - `failed`: ts → reason, for sends that exhausted auto-retry (red + Retry).
 * - `handed`: those of `pending` the server delivers by itself, for good: there
 *   is nothing to take back or send again.
 */
export interface DeliverySnapshot {
	pending: Set<number>;
	handed?: Set<number>;
	retrying: Map<number, { attempt: number; max: number }>;
	failed: Map<number, string>;
}
type DeliveryCb = (snap: DeliverySnapshot) => void;

/** One tracked outbound message and its auto-retry lifecycle. */
interface TrackedSend {
	sid: string;
	/** the optimistic echo's `ts` — stable identity of the bubble in a session */
	ts: number;
	text: string;
	/** structured AskUserQuestion answer — per-question 0-based option picks.
	 * Carried on every retry so the daemon can drive the real form
	 * natively instead of dismissing it (which claude records as declined). */
	askPicks?: number[][];
	/** The prompt the picks are for; the daemon refuses them for any other. */
	promptId?: string;
	/** It was given to the socket once, whether that took it or not. */
	tried?: boolean;
	/** the turn's identity, re-sent on every retry so a retried frame the
	 * server did receive produces the same turn id as the first attempt */
	turnId?: string;
	dictated?: boolean;
	followup?: SendFollowup;
	/** All of it is the person's own, typed or dictated. */
	typed?: boolean;
	/** correlation id of the CURRENT attempt (rotates each retry) */
	clientMsgId: string;
	/** attempts dispatched so far (0 before the first dispatch) */
	attempt: number;
	phase: 'pending' | 'backoff' | 'failed';
	reason?: string;
	/** ack-timeout (pending) or backoff (backoff) handle */
	timer?: ReturnType<typeof setTimeout>;
}

// Auto-retry tuning. A dropped/failed send re-attempts with
// exponential backoff + jitter before giving up and going red; the user can
// always retry manually (which resets the counter).
const ACK_TIMEOUT_MS = 8000;
const MAX_ATTEMPTS = 5;

/** Re-dispatch delay for a send parked on a missing socket. Off the backoff
 *  ladder: it is waiting for a transport, not backing off a server. */
const RECONNECT_PARK_MS = 1000;

const BACKOFF_BASE_MS = 1000;
const BACKOFF_CAP_MS = 30000;
export function backoffDelay(attempt: number): number {
	// attempt is 1-based (1 = first attempt just failed). Full jitter on top of
	// an exponential base, capped.
	const base = Math.min(BACKOFF_CAP_MS, BACKOFF_BASE_MS * 2 ** (attempt - 1));
	return Math.round(base * (0.75 + Math.random() * 0.5));
}

/** What the tracker needs from the socket it sends through. */
export interface DeliveryHost {
	sendMessage(
		id: string,
		content: string,
		clientMsgId?: string,
		askPicks?: number[][],
		turnId?: string,
		dictated?: boolean,
		followup?: SendFollowup,
		promptId?: string,
		typed?: boolean
	): boolean;
	connect(): void;
	forceReconnect(): void;
	awaitCommand(commandId: string, timeoutMs?: number): Promise<CommandOutcome>;
}

/** Tracked outbound sends and their ack/auto-retry lifecycle. */
export class DeliveryTracker {
	/**
	 * Tracked outbound sends with their auto-retry state, keyed
	 * sid → ts. Lives here (not in the drawer) so a failed/in-flight send and
	 * its retry loop survive the drawer being closed and reopened. Not reactive
	 * — changes are pushed to subscribers via `deliveryCbs`.
	 */
	private sends = new Map<string, Map<number, TrackedSend>>();
	/** clientMsgId → the send it belongs to, for ack correlation. */
	private ackIndex = new Map<string, { sid: string; ts: number }>();
	private deliveryCbs = new KeyedListeners<DeliverySnapshot>();
	private handed = new Map<string, Set<number>>();
	/** Nobody is signed in: sends wait. */
	private held = false;

	constructor(private host: DeliveryHost) {}

	// ── Tracked send + auto-retry ────────────────────────────────
	// The drawer creates the optimistic echo (it owns the `live` list + the
	// `ts` ordering) and hands us (sid, text, ts); we own the dispatch + ack
	// timeout + backoff retry loop, so the delivery state outlives the drawer.
	/** Begin tracking + dispatching a send. Returns whether the first frame
	 * actually left the socket (the caller uses this only for its optimistic
	 * working/ask UX — delivery itself is driven by acks + retries). */
	trackedSend(
		sid: string,
		text: string,
		ts: number,
		askPicks?: number[][],
		turnId?: string,
		dictated?: boolean,
		followup?: SendFollowup,
		promptId?: string,
		typed?: boolean
	): boolean {
		const send: TrackedSend = {
			sid,
			ts,
			text,
			askPicks,
			promptId,
			turnId,
			dictated,
			followup,
			typed,
			clientMsgId: '',
			attempt: 0,
			phase: 'pending'
		};
		this.track(send);
		this.keep(send);
		return this.dispatch(send);
	}

	/** A message an earlier page could not deliver: red, for the user to send
	 * again under its old turn id. */
	restoreSend(sid: string, ts: number, { text, turnId, dictated, followup, typed, promptId }: UnsentMessage) {
		const send: TrackedSend = {
			sid,
			ts,
			text,
			promptId,
			turnId,
			dictated,
			followup,
			typed,
			clientMsgId: '',
			attempt: 0,
			phase: 'failed',
			reason: 'the page was closed before it was delivered'
		};
		this.track(send);
		this.keep(send);
		this.notifyDelivery(sid);
	}

	private track(send: TrackedSend) {
		let m = this.sends.get(send.sid);
		if (!m) {
			m = new Map();
			this.sends.set(send.sid, m);
		}
		m.set(send.ts, send);
	}

	/** Survives this page until the server has it. A picked option does not: its
	 * question comes back by itself, and might be another one by then. */
	private keep({ sid, ts, text, turnId, dictated, followup, typed, askPicks, promptId }: TrackedSend) {
		if (!askPicks) unsent.keep(sid, { ts, text, turnId, dictated, followup, typed, promptId });
	}

	/** Manually retry a failed send — resets the attempt counter. */
	retryNow(sid: string, ts: number) {
		const send = this.sends.get(sid)?.get(ts);
		if (!send) return;
		this.clearTimer(send);
		send.attempt = 0;
		if (send.reason === CUT_SHORT) send.turnId = newTurnId();
		// Typed words are worth sending also when their question is gone.
		if (send.reason === ANSWERED_ALREADY && !send.askPicks) send.promptId = undefined;
		send.reason = undefined;
		this.dispatch(send);
	}

	/** Stop tracking a send (delivered, or pulled back into the composer to
	 * edit). Drops its timer + ack correlation. */
	cancelSend(sid: string, ts: number) {
		this.clearSend(sid, ts);
	}

	/** Send nothing more of a session by itself; its messages stay, red. */
	stopSending(sid: string, reason: string) {
		for (const send of this.sends.get(sid)?.values() ?? []) if (send.timer) this.giveUp(send, reason);
	}

	/** Forget all tracked sends for a session (e.g. on archive). */
	clearDelivery(sid: string) {
		const m = this.sends.get(sid);
		if (m) {
			for (const s of m.values()) this.clearTimer(s);
			this.sends.delete(sid);
		}
		unsent.clear(sid);
		this.notifyDelivery(sid);
	}

	/** The sign-in ran out. What the server has not confirmed goes out again,
	 * under its turn id, once the same person is back. */
	hold() {
		this.held = true;
		for (const [sid, m] of this.sends) {
			for (const s of m.values()) if (s.timer) this.wait(s);
			this.notifyDelivery(sid);
		}
	}

	/** Somebody is signed in; the next socket sends what waited. */
	resume() {
		this.held = false;
	}

	private wait(send: TrackedSend) {
		this.clearTimer(send);
		send.phase = 'backoff';
		send.reason = 'not signed in';
	}

	/** The person signs out: nothing of theirs is kept, written back by a late
	 * answer, or sent for whoever signs in next. */
	forgetAll() {
		const sessions = new Set([...this.sends.keys(), ...this.handed.keys()]);
		for (const m of this.sends.values()) for (const s of m.values()) this.clearTimer(s);
		this.sends.clear();
		this.ackIndex.clear();
		this.handed.clear();
		for (const sid of sessions) {
			unsent.clear(sid);
			this.notifyDelivery(sid);
		}
	}

	/** The server is delivering this message, or has. */
	setHanded(sid: string, ts: number, on: boolean) {
		const all = new Set(this.handed.get(sid));
		if (on === all.has(ts)) return;
		if (on) all.add(ts);
		else all.delete(ts);
		if (all.size) this.handed.set(sid, all);
		else this.handed.delete(sid);
		this.notifyDelivery(sid);
	}

	/** Current delivery snapshot for a session — seed for a freshly-(re)opened
	 * drawer; also pushed on every change via `onDelivery`. */
	deliverySnapshot(sid: string): DeliverySnapshot {
		const pending = new Set<number>();
		const retrying = new Map<number, { attempt: number; max: number }>();
		const failed = new Map<number, string>();
		const m = this.sends.get(sid);
		if (m) {
			for (const s of m.values()) {
				if (s.phase === 'failed') {
					failed.set(s.ts, s.reason ?? 'not delivered');
				} else {
					pending.add(s.ts);
					if (s.phase === 'backoff')
						// A send parked before its first successful write sits at
						// attempt 0; the hint counts from 1.
						retrying.set(s.ts, { attempt: Math.max(1, s.attempt), max: MAX_ATTEMPTS });
				}
			}
		}
		const handed = this.handed.get(sid);
		if (!handed) return { pending, retrying, failed };
		for (const ts of handed) pending.add(ts);
		return { pending, retrying, failed, handed: new Set(handed) };
	}

	/** Subscribe to a session's delivery state. Fires immediately with the
	 * current snapshot and on every change. Returns an unsubscribe fn. */
	onDelivery(sid: string, cb: DeliveryCb): () => void {
		const off = this.deliveryCbs.add(sid, cb);
		cb(this.deliverySnapshot(sid));
		return off;
	}

	/** A send that failed because the socket was down is parked in `backoff`;
	 * once connected again, retry it immediately rather than waiting out the
	 * timer. */
	redispatchParked() {
		for (const m of this.sends.values()) {
			for (const s of m.values()) {
				if (s.phase === 'backoff') {
					this.clearTimer(s);
					this.dispatch(s);
				}
			}
		}
	}

	private clearTimer(send: TrackedSend) {
		if (send.timer) {
			clearTimeout(send.timer);
			send.timer = undefined;
		}
	}

	/** Send one attempt: rotate the correlation id, write the frame, and arm an
	 * ack timeout. A dropped frame (socket down) schedules a backoff retry. */
	private dispatch(send: TrackedSend): boolean {
		this.clearTimer(send);
		const unnamed = send.askPicks && !send.promptId;
		if (unnamed && send.tried) return this.giveUp(send, PICKED_OFFLINE);
		send.tried = true;
		if (this.held) {
			this.wait(send);
			this.notifyDelivery(send.sid);
			return false;
		}
		send.attempt += 1;
		const cid =
			typeof crypto !== 'undefined' && crypto.randomUUID
				? crypto.randomUUID()
				: `${send.ts}-${send.attempt}`;
		// Drop the previous attempt's correlation so a late, superseded ack is ignored.
		if (send.clientMsgId) this.ackIndex.delete(send.clientMsgId);
		send.clientMsgId = cid;
		this.ackIndex.set(cid, { sid: send.sid, ts: send.ts });
		const ok = this.host.sendMessage(
			send.sid,
			send.text,
			cid,
			send.askPicks,
			send.turnId,
			send.dictated,
			send.followup,
			send.promptId,
			send.typed
		);
		if (!ok) {
			// A frame that never left the client is not a delivery attempt: the
			// budget measures sends the server ignored. Counting failed writes
			// would spend MAX_ATTEMPTS on a slow reconnect and turn "offline"
			// into a permanently red message.
			send.attempt -= 1;
			this.host.connect();
			if (unnamed) return this.giveUp(send, PICKED_OFFLINE);
			this.parkForReconnect(send);
			return false;
		}
		send.phase = 'pending';
		send.reason = undefined;
		send.timer = setTimeout(() => this.onAckTimeout(send), ACK_TIMEOUT_MS);
		this.notifyDelivery(send.sid);
		return true;
	}

	/** A frame that left an `OPEN` socket and drew no ack is the signature of a
	 * half-open connection, so the retry needs a new socket — every further
	 * attempt on this one would time out identically. Park the send first, so
	 * the new socket's `onopen` finds it and re-dispatches. */
	private onAckTimeout(send: TrackedSend) {
		this.onAttemptFailed(send, 'no response from server');
		this.host.forceReconnect();
	}

	/** Hold a send until the socket is back without spending retry budget.
	 *  `onopen` re-dispatches it; the timer is only a backstop for a reconnect
	 *  that never completes. */
	private parkForReconnect(send: TrackedSend) {
		this.clearTimer(send);
		send.phase = 'backoff';
		send.reason = 'not connected — reconnecting';
		send.timer = setTimeout(() => this.dispatch(send), RECONNECT_PARK_MS);
		this.notifyDelivery(send.sid);
	}

	private giveUp(send: TrackedSend, reason: string): false {
		this.setHanded(send.sid, send.ts, false);
		this.clearTimer(send);
		send.phase = 'failed';
		send.reason = reason;
		this.notifyDelivery(send.sid);
		return false;
	}

	/** An attempt failed (bad ack, ack timeout, or dropped frame): schedule a
	 * backoff retry, or give up (red + manual Retry) once attempts are spent. */
	private onAttemptFailed(send: TrackedSend, reason: string) {
		this.clearTimer(send);
		if (send.attempt >= MAX_ATTEMPTS || reason === ANSWERED_ALREADY || reason === CUT_SHORT) {
			this.giveUp(send, reason);
			return;
		}
		send.phase = 'backoff';
		send.reason = reason;
		send.timer = setTimeout(() => this.dispatch(send), backoffDelay(send.attempt));
		this.notifyDelivery(send.sid);
	}

	resolveAck(ack: MessageAck) {
		const idx = this.ackIndex.get(ack.client_msg_id);
		if (!idx) return;
		this.ackIndex.delete(ack.client_msg_id);
		const send = this.sends.get(idx.sid)?.get(idx.ts);
		// Ignore a stale ack for a superseded attempt (a newer retry rotated the id).
		if (!send || send.clientMsgId !== ack.client_msg_id) return;
		if (!ack.ok) {
			this.onAttemptFailed(send, ack.error ?? 'could not deliver to the agent');
			return;
		}
		if (!ack.command_id) {
			this.clearSend(idx.sid, idx.ts);
			return;
		}
		// The server has it: from here a reload loses nothing.
		unsent.forget(idx.sid, idx.ts);
		// An ok ack only means the frame was queued toward a daemon. Hold the
		// send until the adapter reports it actually delivered, so a reply that
		// reached the wrong daemon goes red instead of vanishing.
		this.clearTimer(send);
		const id = ack.command_id;
		const settle = (res: CommandOutcome, handed: boolean) => {
			const current = this.sends.get(idx.sid)?.get(idx.ts);
			if (!current || current.clientMsgId !== ack.client_msg_id) return;
			if (res.ok) this.clearSend(idx.sid, idx.ts);
			else if (!res.timedOut) {
				this.setHanded(idx.sid, idx.ts, false);
				this.keep(current);
				this.onAttemptFailed(current, res.error ?? 'the agent did not accept the message');
			} else if (handed) this.giveUp(current, UNCONFIRMED);
			else {
				this.setHanded(idx.sid, idx.ts, true);
				void this.host.awaitCommand(id, HANDED_TIMEOUT_MS).then((late) => settle(late, true));
			}
		};
		void this.host.awaitCommand(id, DELIVERY_ACK_TIMEOUT_MS).then((res) => settle(res, false));
	}

	/** The transcript shows these turns: they have arrived, whether their result
	 *  was heard or not. */
	arrived(sid: string, turnIds: (string | null)[]) {
		for (const send of [...(this.sends.get(sid)?.values() ?? [])]) {
			if (send.turnId && turnIds.includes(send.turnId)) this.clearSend(sid, send.ts);
		}
	}

	private clearSend(sid: string, ts: number) {
		unsent.forget(sid, ts);
		const m = this.sends.get(sid);
		const send = m?.get(ts);
		if (send) {
			this.clearTimer(send);
			if (send.clientMsgId) this.ackIndex.delete(send.clientMsgId);
			m?.delete(ts);
			this.setHanded(sid, ts, false);
		}
		this.notifyDelivery(sid);
	}

	private notifyDelivery(sid: string) {
		if (!this.deliveryCbs.has(sid)) return;
		this.deliveryCbs.emit(sid, this.deliverySnapshot(sid));
	}
}
