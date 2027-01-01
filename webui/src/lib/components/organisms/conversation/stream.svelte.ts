// WS subscription + live-event/permission/ask/delivery state and the send
// orchestration for the conversation drawer. This is the "event context": it owns the live buffer,
// the optimistic-reply echoes, and the per-message delivery tracking, and drives
// the activity ("Working…") indicator.
//
// Live state is kept here (component-local, fed by ws listener callbacks) rather
// than read off the ws singleton from a $derived — a $derived reading the
// singleton's keyed state does NOT re-run on mutation (see ws.svelte.ts header).
import { untrack } from 'svelte';
import type { AgentEvent } from '@bindings/AgentEvent';
import type { AnswerUserActionRequest } from '@bindings/AnswerUserActionRequest';
import type { SendFollowup } from '@bindings/SendFollowup';
import type { TodoEntry } from '@bindings/TodoEntry';
import type { UserAction } from '@bindings/UserAction';
import type { UserActionAnswered } from '@bindings/UserActionAnswered';
import type { UserActionStatus } from '@bindings/UserActionStatus';
import {
	ws,
	userMsgKey,
	turnIdOf,
	type PermReq,
	type LiveAsk,
	type LivePlan,
	type SoftLimitBlock,
	type ToolBlock
} from '#lib/ws.svelte.ts';
import type { Draft } from '#lib/ws/liveText.ts';
import { traceSend } from '#lib/telemetry.ts';
import { eventDedup, markLive, parseAsk, parseTodos, todoProgress as deriveTodoProgress } from './format';
import { resultAnswers } from './lines';
import {
	agentActivityAt,
	lastProseLine,
	toolInvocationSummary,
	workingAfter,
	type ActivityTool
} from './activity';
import type { AskQuestion, TodoItem, TodoProgress } from './types';
import { drawerTodos, isTaskEvent } from './taskList';
import { endpoints } from '#lib/queries/index.ts';
import { newTurnId } from '#lib/turnid.ts';
import { dictatedPrompt } from '#lib/voice/dictatedMark.ts';
import { unsent } from '#lib/ws/unsent.ts';

// Fold a live ws event into the cached conversation tail. Returns `prev` by
// identity when nothing changes, so a known event doesn't re-render the drawer.
//
// Both guards protect the `after=` delta cursor. A seq-less event is dropped
// because an optimistic echo's synthetic `maxSeq + 1` is not a `stream_events`
// id and would make the next delta skip real events; an absent or empty entry
// is never seeded because a tail with no base makes the next delta start
// mid-conversation.
export function mergeLiveEvent(
	prev: AgentEvent[] | undefined,
	ev: AgentEvent
): AgentEvent[] | undefined {
	markLive(ev);
	if (!prev?.length) return prev;
	const seq = ev.seq;
	if (seq === null || seq === undefined) return prev;
	if (prev.some((e) => e.seq === seq)) return prev;
	const fresh = eventDedup();
	for (const e of prev) fresh(e);
	if (!fresh(ev)) return prev;
	const tail = prev[prev.length - 1].seq;
	if (tail != null && Number(seq) > Number(tail)) return [...prev, ev];
	const at = prev.findIndex((e) => e.seq != null && Number(e.seq) > Number(seq));
	return at < 0 ? [...prev, ev] : [...prev.slice(0, at), ev, ...prev.slice(at)];
}

const askIdentity = (q: LiveAsk): string => JSON.stringify([q.question, q.questions]);

export interface StreamOpts {
	// The open session id (reactive getter).
	id: () => string;
	// Whether the session is archived (reactive getter) — guards sends.
	archived: () => boolean;
	// Current fetched-history events, for stamping the optimistic reply's ts and
	// seeding `known` (reactive getter).
	historyData: () => AgentEvent[] | undefined;
	// Re-pin the viewport to the bottom (sticky) on send/retry.
	pin: () => void;
	// Invalidate the conversation query (forced refetch on focus/reconnect).
	invalidateConversation: () => void;
	// Invalidate the sessions list (reflect a new turn without waiting for poll).
	invalidateSessions: () => void;
	// Fold a server-sent live event into the `["conversation", sid]` cache.
	mergeIntoCache: (sid: string, ev: AgentEvent) => void;
	// The session's stored task list (reactive getter).
	sessionTodos?: () => readonly TodoEntry[] | undefined;
}

// Lets the daemon's settled snapshot of the task folder land before the refetch.
const TASK_REFRESH_MS = 3000;

export class ConversationStream {
	#opts: StreamOpts;

	live = $state<AgentEvent[]>([]);
	/** Answers still being written; the finished message takes their place. */
	drafts = $state.raw<readonly Draft[]>([]);
	perms = $state<PermReq[]>([]);
	// Live AskUserQuestion: delivered by the daemon's PreToolUse hook the
	// instant the form renders. Null when none pending.
	ask = $state<LiveAsk | null>(null);
	// Live ExitPlanMode plan prompt: delivered by the daemon's
	// PreToolUse hook the instant the plan-approval prompt renders. Null when
	// none pending. Answered like an ask (digit picks 1-3 / free-text refine).
	plan = $state<LivePlan | null>(null);
	// Per-account soft-limit block: the gateway refused this session's
	// request because cctui's share of the account window is at cap. Drives the
	// per-chat "soft limit reached → continue on another account" banner. Null
	// when no block is active.
	softLimit = $state<SoftLimitBlock | null>(null);
	toolBlock = $state<ToolBlock | null>(null);
	// Folded last-write-wins: the list mutates many times per turn and only its
	// latest state is meaningful.
	todos = $state<TodoItem[] | null>(null);
	// A live `TodoWrite` / `update_plan` outranks a stored task list until the
	// next task step.
	#liveTodos = $state(false);
	#taskRefresh: ReturnType<typeof setTimeout> | null = null;
	// What the agent is waiting on from the user. Server-authoritative: seeded by
	// an HTTP read on subscribe, then replaced whole by every ws push.
	userActions = $state<UserAction[]>([]);
	// Activity-banner state. Stamped with the browser clock at receipt rather
	// than the event's daemon `ts`, which is a different clock and would skew
	// every elapsed reading.
	currentTool = $state<ActivityTool | null>(null);
	#currentToolUseId: string | null = null;
	turnStartedAt = $state<number | null>(null);
	turnTokensIn = $state(0);
	turnTokensOut = $state(0);
	lastAssistantLine = $state<string | null>(null);
	// Per-message delivery state, mirrored from the ws singleton so a
	// failed/in-flight send survives the drawer being reopened.
	pendingReplies = $state<Set<number>>(new Set());
	/** Of those, the ones the server delivers by itself. */
	handedReplies = $state<Set<number>>(new Set());
	failedReplies = $state<Map<number, string>>(new Map());
	retryingReplies = $state<Map<number, { attempt: number; max: number }>>(new Map());
	// Activity indicator: true while claude is processing this turn.
	working = $state(false);
	/** Newest agent event seen live, in ms: anchors the cold-cache clock. */
	lastAgentAt = $state<number | null>(null);
	// Optimistic answer lock: locks both ask render sites to their
	// answered state while a reply is in flight.
	answering = $state(false);
	// Bumped to force a full re-subscribe + history refetch (e.g. on tab focus
	// after the ws may have gone half-open while backgrounded).
	resubTick = $state(0);
	// Question texts answered (by us) or resolved (by the daemon) this visit,
	// keyed per session so switching sessions can't cross-suppress.
	resolvedAsks = $state<Set<string>>(new Set());

	constructor(opts: StreamOpts) {
		this.#opts = opts;
	}

	/** The draft a finished message was drawn as, if this page saw it written. */
	draftOf(ts: number, text: string): string | undefined {
		return ws.draftOf(this.#opts.id(), ts, text);
	}

	// (Re)subscribe + register listeners for a session. Call from a component
	// $effect that reads `id` and `resubTick` so it re-runs on a session switch or
	// forced resubscribe; the returned teardown unsubscribes. Untracked: the
	// listeners fire synchronously on registration, and any state they read
	// would otherwise re-run the effect and drop the subscription.
	subscribe(sid: string): () => void {
		return untrack(() => this.#subscribe(sid));
	}

	#subscribe(sid: string): () => void {
		const buffered = ws.bufferedEvents(sid);
		this.live = buffered;
		this.lastAgentAt = buffered.reduce<number | null>(agentActivityAt, null);
		if (sid !== this.#subscribedSid) {
			this.#subscribedSid = sid;
			this.answering = false;
			this.#answeredAsk = null;
			this.#answeredPlan = null;
			this.#heldAsk = null;
			this.#heldPlan = null;
		}
		this.working = buffered.reduce(workingAfter, false);
		this.todos = null;
		this.#liveTodos = false;
		this.#resetActivity();
		ws.subscribe(sid);
		const offStream = ws.onStream(sid, (ev) => {
			// Ahead of the echo skip below: the cache must take the server's copy of
			// a user message (it carries the real `seq`) even when `live` keeps the
			// optimistic one instead. The drawer collapses the pair by `eventSig`.
			this.#opts.mergeIntoCache(sid, ev);
			// Skip a server-echoed user message that duplicates our optimistic one.
			// By identity first: Claude re-encodes one turn several ways, so only
			// the turn id recognises the second and third copies as the same turn.
			const turnId = turnIdOf(ev);
			if (turnId !== null && this.live.some((e) => turnIdOf(e) === turnId)) return;
			const key = userMsgKey(ev);
			const echoed = (e: AgentEvent) => e.type === 'reply' && userMsgKey(e) === key;
			if (key !== null && this.live.some(echoed)) return;
			this.live = [...this.live, ev];
			// Agent output past a pending ask/plan means it was resolved out-of-band
			// (a half-open ws can miss AskResolved). The hook's ask outruns the
			// transcript tail, so only output after the ask's own tool call counts.
			// User echoes (key !== null) never clear a prompt.
			if (ev.type !== 'heartbeat' && key === null) {
				// No live ask/plan event is guaranteed to release the lock after an
				// answer sent from a transcript card.
				if (ev.type !== 'tool_result') {
					this.answering = false;
					this.#heldAsk = null;
					this.#heldPlan = null;
				}
				const backlog = this.ask !== null && !this.#askCallSeen;
				if (backlog && this.#isLiveAskCall(ev)) this.#askCallSeen = true;
				if (this.ask && !backlog) {
					this.markAsksResolved(this.liveAskQuestions, this.ask.question);
					this.ask = null;
					ws.clearAsk(this.#opts.id());
				}
				if (this.plan) {
					this.plan = null;
					ws.clearPlan(this.#opts.id());
				}
			}
			if (ev.type === 'tool_call' && (ev.tool === 'TodoWrite' || ev.tool === 'update_plan')) {
				const t = parseTodos(ev.input);
				if (t) {
					this.todos = t;
					this.#liveTodos = true;
				}
			} else if (isTaskEvent(ev)) {
				this.#liveTodos = false;
				this.#refreshTasks();
			}
			this.#trackActivity(ev);
			this.working = workingAfter(this.working, ev);
			this.lastAgentAt = untrack(() => agentActivityAt(this.lastAgentAt, ev));
		});
		const offDrafts = ws.onDrafts(sid, (drafts) => {
			this.drafts = drafts;
		});
		const offEcho = ws.onEcho(sid, (change) => {
			if ('shown' in change) {
				const turnId = turnIdOf(change.shown);
				if (this.live.some((e) => turnIdOf(e) === turnId)) return;
				this.live = [...this.live, change.shown];
				this.#began();
				return;
			}
			const { ts } = change.gone;
			this.live = this.live.filter((e) => !(e.type === 'reply' && e.ts === ts));
			if (change.lost) this.working = ws.bufferedEvents(sid).reduce(workingAfter, false);
		});
		const offPerms = ws.onPerms(sid, (list) => {
			this.perms = list;
			// A permission prompt means claude is blocked on the user, not working.
			if (list.length) this.working = false;
		});
		// The listeners fire once on registration with the current value; that
		// null is not a resolution and must not release an answer's lock.
		let registered = false;
		const offAsk = ws.onAsk(sid, (q) => {
			if (q === null) this.#heldAsk = null;
			else if (this.answering && askIdentity(q) === this.#answeredAsk) {
				this.#heldAsk = q;
				return;
			}
			// A pending ask resolving (answered here, from the TUI, or timed out)
			// means its late transcript line must stay suppressed.
			if (!q && this.ask) this.markAsksResolved(this.liveAskQuestions, this.ask.question);
			this.ask = q;
			this.#askCallSeen = untrack(() =>
				[...(this.#opts.historyData() ?? []), ...this.live].some((e) => this.#isLiveAskCall(e))
			);
			// A fresh ask (or a resolution) supersedes any in-flight answer lock.
			if (q || registered) this.answering = false;
			// A pending question means claude is waiting on the user, not working.
			if (q) this.working = false;
		});
		const offPlan = ws.onPlan(sid, (p) => {
			if (p === null) this.#heldPlan = null;
			else if (this.answering && p.plan === this.#answeredPlan) {
				this.#heldPlan = p;
				return;
			}
			this.plan = p;
			// A fresh plan (or a resolution) supersedes any in-flight answer lock.
			if (p || registered) this.answering = false;
			// A pending plan means claude is waiting on the user, not working.
			if (p) this.working = false;
		});
		registered = true;
		const offSoftLimit = ws.onSoftLimit(sid, (sl) => {
			this.softLimit = sl;
		});
		const offToolBlock = ws.onToolBlock(sid, (b) => {
			this.toolBlock = b;
		});
		const offUserActions = ws.onUserActions(sid, (list) => {
			this.userActions = list;
		});
		// The ws only carries changes, so a pane opening on a session that already
		// has a list would otherwise show nothing until the next add or tick.
		void endpoints.userActions(sid).then(
			(res) => {
				if (this.#opts.id() === sid) ws.setUserActions(sid, res.items);
			},
			() => {}
		);
		// Mirror the singleton's per-session delivery state. Fires
		// immediately with the current snapshot and on every ack / auto-retry.
		const offDelivery = ws.onDelivery(sid, (snap) => {
			this.pendingReplies = snap.pending;
			this.handedReplies = snap.handed ?? new Set();
			this.failedReplies = snap.failed;
			this.retryingReplies = snap.retrying;
			// A failed answer must not leave the ask sites locked "Answering…"
			// forever.
			if (snap.failed.size) {
				this.answering = false;
				this.#restoreHeld();
			}
		});
		return () => {
			if (this.#taskRefresh) clearTimeout(this.#taskRefresh);
			this.#taskRefresh = null;
			offStream();
			offDrafts();
			offEcho();
			offPerms();
			offAsk();
			offPlan();
			offSoftLimit();
			offToolBlock();
			offUserActions();
			offDelivery();
			ws.unsubscribe(sid);
			// The same session can be open in two panes; dropping
			// the buffer while another pane still holds it would blank that pane.
			if (ws.subscriberCount(sid) === 0) ws.clearStream(sid);
		};
	}

	// When the tab is backgrounded the ws can go half-open and miss events; on
	// return force a fresh history refetch + re-subscribe (via resubTick) so the
	// chat catches up. Call from a component $effect; returns the listener teardown.
	installVisibilityRefresh(): () => void {
		return ws.onRefocus(() => {
			this.#opts.invalidateConversation();
			this.resubTick++;
		});
	}

	#resetActivity() {
		this.currentTool = null;
		this.turnStartedAt = null;
		this.turnTokensIn = 0;
		this.turnTokensOut = 0;
		this.lastAssistantLine = null;
	}

	#trackActivity(ev: AgentEvent) {
		if (ev.type === 'turn_end') {
			this.currentTool = null;
			this.turnStartedAt = null;
			return;
		}
		if (ev.type === 'heartbeat') return;
		if (this.turnStartedAt === null) {
			this.turnStartedAt = Date.now();
			this.turnTokensIn = 0;
			this.turnTokensOut = 0;
		}
		switch (ev.type) {
			case 'tool_call':
				this.currentTool = {
					tool: ev.tool,
					summary: toolInvocationSummary(ev.tool, ev.input),
					startedAt: Date.now()
				};
				this.#currentToolUseId = ev.tool_use_id ?? null;
				break;
			case 'tool_result':
				// Only the matching call clears the banner: a late result for an
				// earlier call must not blank a tool that has already started.
				if (
					this.currentTool &&
					resultAnswers({ tool: this.currentTool.tool, toolUseId: this.#currentToolUseId }, ev)
				) {
					this.currentTool = null;
				}
				break;
			case 'text': {
				if (ev.usage) {
					this.turnTokensIn += ev.usage.tokens_in;
					this.turnTokensOut += ev.usage.tokens_out;
				}
				if (ev.kind) break;
				const line = lastProseLine(ev.content);
				if (line) {
					this.lastAssistantLine = line;
					this.currentTool = null;
				}
				break;
			}
			case 'reply':
				this.lastAssistantLine = null;
				this.currentTool = null;
				break;
			case 'context_reset':
				this.#resetActivity();
				break;
		}
	}

	// Null when the session never produced a task list — callers render nothing
	// rather than a zero state.
	get todoProgress(): TodoProgress | null {
		return deriveTodoProgress(drawerTodos(this.#opts.sessionTodos?.(), this.todos, this.#liveTodos));
	}

	#refreshTasks() {
		if (this.#taskRefresh) clearTimeout(this.#taskRefresh);
		this.#taskRefresh = setTimeout(() => {
			this.#taskRefresh = null;
			this.#opts.invalidateSessions();
		}, TASK_REFRESH_MS);
	}

	// Parsed structured questions for the live prompt, or null → text fallback.
	get liveAskQuestions(): AskQuestion[] | null {
		return this.ask?.questions ? parseAsk({ questions: this.ask.questions }) : null;
	}

	#askCallSeen = false;

	// A subscribe replays the prompt an in-flight answer is for; it stays held
	// until that answer settles, so the form cannot be answered twice.
	#subscribedSid: string | null = null;
	#answeredAsk: string | null = null;
	#answeredPlan: string | null = null;
	#heldAsk: LiveAsk | null = null;
	#heldPlan: LivePlan | null = null;

	#restoreHeld() {
		if (this.#heldAsk) this.ask = this.#heldAsk;
		if (this.#heldPlan) this.plan = this.#heldPlan;
		this.#heldAsk = null;
		this.#heldPlan = null;
	}

	#isLiveAskCall(ev: AgentEvent): boolean {
		if (!this.ask || ev.type !== 'tool_call' || ev.tool !== 'AskUserQuestion') return false;
		const q = parseAsk(ev.input)?.[0]?.question;
		if (!q) return false;
		const liveQ = this.liveAskQuestions?.[0]?.question;
		return liveQ !== undefined ? q === liveQ : this.ask.question.includes(q);
	}

	#askKey = (q: string) => `${this.#opts.id()}|${q}`;
	markAsksResolved(qs: { question: string }[] | null, fallback?: string) {
		const next = new Set(this.resolvedAsks);
		for (const q of qs ?? []) next.add(this.#askKey(q.question));
		if (!qs?.length && fallback) next.add(this.#askKey(fallback));
		this.resolvedAsks = next;
	}

	// Dedupe the two ask render sites: suppress a transcript ask line
	// that carries the same question as a pending/resolved live ask.
	isDupeOfLiveAsk = (a: AskQuestion[]): boolean => {
		const q = a[0]?.question;
		if (!q) return false;
		// Already answered/resolved this session.
		if (this.resolvedAsks.has(this.#askKey(q))) return true;
		if (!this.ask) return false;
		const liveQ = this.liveAskQuestions?.[0]?.question;
		if (liveQ !== undefined) return q === liveQ;
		// Text-only fallback delivery: the flattened `question` embeds the text.
		return this.ask.question.includes(q);
	};

	// Optimistic echo of a user-typed message. Kept in the ws singleton (not just
	// local `live`) so a resubscribe/reconnect that rebuilds `live` doesn't drop a
	// message claude already received. Stamps the echo just past the newest known
	// event rather than with the browser clock so it sorts last.
	#pushOptimisticReply(text: string, turnId: string): number {
		const id = this.#opts.id();
		const known = [...(this.#opts.historyData() ?? []), ...this.live];
		const maxTs = known.reduce((m, e) => Math.max(m, e.ts), 0);
		const ts = Math.max(Date.now(), maxTs + 1);
		// Stamp a causal `seq` just past the newest known event so the
		// echo sorts last under `orderEvents`, matching the `ts` bump above.
		const maxSeq = known.reduce((m, e) => Math.max(m, e.seq ?? 0), 0);
		const ev: AgentEvent = { type: 'reply', content: text, ts, seq: maxSeq + 1, turn_id: turnId };
		ws.recordOptimistic(id, ev);
		this.live = [...this.live, ev];
		return ts;
	}

	// Create the optimistic echo and hand the send off to the ws singleton (which
	// owns dispatch + ack timeout + auto-retry). Returns true if the first frame
	// left the socket.
	#sendTracked(text: string, dictated: boolean, followup: SendFollowup, typed: boolean): boolean {
		const turnId = newTurnId();
		const ts = this.#pushOptimisticReply(dictated ? dictatedPrompt(text) : text, turnId);
		const id = this.#opts.id();
		return traceSend('ui.message.send', { 'cctui.session_id': id, 'cctui.dictated': dictated }, () =>
			ws.trackedSend(id, text, ts, undefined, turnId, dictated || undefined, followup, undefined, typed || undefined)
		);
	}

	/** Messages that never reached the server because the page went away: back as
	 * red bubbles with Retry, unless `history` shows that they did arrive. */
	async restoreUnsent(history: AgentEvent[]): Promise<void> {
		const id = this.#opts.id();
		ws.spokenHistory(id, history);
		const left = await unsent.orphans(id);
		if (!left.length || id !== this.#opts.id()) return;
		const arrived = new Set(history.map(turnIdOf));
		for (const message of left) {
			if (!unsent.forget(id, message.ts)) continue;
			const { text, dictated, turnId = newTurnId() } = message;
			if (arrived.has(turnId)) continue;
			const ts = this.#pushOptimisticReply(dictated ? dictatedPrompt(text) : text, turnId);
			ws.restoreSend(id, ts, { ...message, turnId });
		}
	}

	#sendAnswer(
		span: string,
		text: string,
		ts: number,
		picks: number[][] | null,
		turnId: string,
		promptId?: string | null
	): boolean {
		const id = this.#opts.id();
		return traceSend(span, { 'cctui.session_id': id, 'cctui.picked': picks !== null }, () =>
			ws.trackedSend(
				id,
				text,
				ts,
				picks ?? undefined,
				turnId,
				undefined,
				undefined,
				promptId ?? undefined
			)
		);
	}

	/** The turn ended without saying so: it failed, or the session died in it. */
	turnLost() {
		this.working = false;
	}

	/** The page was opened in the middle of a turn, so it saw none of it begin. */
	turnFound() {
		this.working = true;
	}

	#began() {
		this.working = true;
		this.lastAgentAt = Date.now();
	}

	// Send a final message body (text + any appended staged-attachment paths).
	// NB: a free-typed send does NOT dismiss a pending AskUserQuestion.
	sendBody(text: string, dictated = false, followup: SendFollowup = 'auto', typed = false) {
		if (!text || this.#opts.archived()) return;
		// Sending always jumps to the latest message (classic chat UX).
		this.#opts.pin();
		const ok = this.#sendTracked(text, dictated, followup, typed);
		if (ok) this.#began();
		this.#opts.invalidateSessions();
	}

	/** To a session this view has left: its files were on their way up when it
	 *  did. The bubble waits there, as that of any message on its way. */
	sendElsewhere(id: string, text: string, dictated = false, followup: SendFollowup = 'auto') {
		if (!text) return;
		const turn_id = newTurnId();
		const ts = Date.now();
		ws.recordOptimistic(id, { type: 'reply', content: dictated ? dictatedPrompt(text) : text, ts, turn_id });
		traceSend('ui.message.send', { 'cctui.session_id': id, 'cctui.dictated': dictated }, () =>
			ws.trackedSend(id, text, ts, undefined, turn_id, dictated || undefined, followup)
		);
		this.#opts.invalidateSessions();
	}

	// Re-send a failed message manually (resets the auto-retry counter). The
	// optimistic echo keeps its `ts`, so the bubble stays put.
	retryFailed(ts: number) {
		if (this.#opts.archived()) return;
		this.#began();
		this.#opts.pin();
		ws.retryNow(this.#opts.id(), ts);
	}

	// Answer an AskUserQuestion. With pure option picks the daemon drives
	// the real form via PTY keystrokes; the flattened text rides along as
	// the carrier for the free-text/fallback path.
	answerQuestion(text: string, picks: number[][] | null, qs?: AskQuestion[] | null) {
		if (this.#opts.archived()) return;
		const turnId = newTurnId();
		const ts = this.#pushOptimisticReply(text, turnId);
		// A card in the transcript can be answered too: its question is the live
		// one only if the words agree.
		const promptId = !qs || qs[0]?.question === this.liveAskQuestions?.[0]?.question ? this.ask?.prompt_id : null;
		// A false send is parked and goes out on reconnect, so the form locks
		// either way.
		const ok = this.#sendAnswer('ui.ask.answer', text, ts, picks, turnId, promptId);
		// Remember the answered questions so the late transcript line never
		// resurfaces as a fresh form.
		this.markAsksResolved(qs ?? this.liveAskQuestions, this.ask?.question);
		const answered = this.ask ? askIdentity(this.ask) : null;
		// Dismiss the live prompt immediately — the daemon's AskResolved arrives a
		// poll later. The dismissal resets the lock, so it goes first.
		this.ask = null;
		ws.clearAsk(this.#opts.id());
		this.#answeredAsk = answered;
		this.answering = true;
		if (ok) this.#began();
		this.#opts.invalidateSessions();
	}

	// Answer an ExitPlanMode plan prompt. A pure pick (1-3) drives the
	// real PTY form natively via keystrokes (the daemon stores a synthetic
	// single-select form in its pending-ask map); a free-text refinement (the
	// "Tell Claude what to change" option) takes the dismiss-then-reply path with
	// `picks = null`. Same trackedSend grammar as `answerQuestion`.
	answerPlan(text: string, picks: number[][] | null) {
		if (this.#opts.archived()) return;
		const turnId = newTurnId();
		const ts = this.#pushOptimisticReply(text, turnId);
		const ok = this.#sendAnswer('ui.plan.answer', text, ts, picks, turnId, this.plan?.prompt_id);
		const answered = this.plan?.plan ?? null;
		this.plan = null;
		ws.clearPlan(this.#opts.id());
		this.#answeredPlan = answered;
		this.answering = true;
		if (ok) this.#began();
		this.#opts.invalidateSessions();
	}

	// Switch this session's account after a soft-limit block. The
	// gateway resolves the worker's opaque token to an account per request, so a
	// switch is a pure server-side rebind — the worker keeps running and its next
	// upstream call lands on the target. Dismiss the banner optimistically; the
	// server's `soft_limit_cleared` confirms a moment later. On failure (e.g.
	// provider mismatch → 409) the banner stays and the error is surfaced.
	async switchAccount(account: string): Promise<void> {
		const id = this.#opts.id();
		await endpoints.switchAccount(id, account);
		this.softLimit = null;
		ws.clearSoftLimit(id);
		this.#opts.invalidateSessions();
	}

	/** Answers an item. `applied` is false when it was answered before, here or
	 *  on another device: the list then shows that answer. */
	async answerUserAction(actionId: string, answer: AnswerUserActionRequest): Promise<UserActionAnswered> {
		const id = this.#opts.id();
		const res = await endpoints.answerUserAction(id, actionId, answer);
		ws.setUserActions(id, res.items);
		this.#opts.invalidateSessions();
		return res;
	}

	async takeBackAnswer(actionId: string): Promise<UserActionAnswered> {
		const id = this.#opts.id();
		const res = await endpoints.takeBackAnswer(id, actionId);
		ws.setUserActions(id, res.items);
		this.#opts.invalidateSessions();
		return res;
	}

	// Tick one "needs you" item as the user. The server answers with the whole
	// list and broadcasts it, so the local state is replaced from its reply rather
	// than patched optimistically — a rejected tick must not look accepted.
	async tickUserAction(actionId: string, status: UserActionStatus): Promise<void> {
		const id = this.#opts.id();
		const res = await endpoints.tickUserAction(id, actionId, status);
		ws.setUserActions(id, res.items);
		this.#opts.invalidateSessions();
	}

	dismissToolBlock(): void {
		ws.dismissToolBlock(this.#opts.id());
	}

	// Discard a still-pending optimistic echo (edit/recover). Stops
	// tracking/retrying the send and drops the echo from both the local
	// buffer and the ws optimistic store. Returns the text as typed (the
	// bubble shows it masked) for the caller to pull into the composer.
	discardOptimistic(ts: number): string | null {
		const id = this.#opts.id();
		const echo = this.live.find((e) => e.type === 'reply' && e.ts === ts);
		ws.cancelSend(id, ts);
		ws.dropOptimistic(id, ts);
		this.live = this.live.filter((e) => !(e.type === 'reply' && e.ts === ts));
		return echo?.type === 'reply' ? echo.content : null;
	}
}
