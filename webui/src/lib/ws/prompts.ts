import type { ServerEvent } from '@bindings/ServerEvent';
import type { UserAction } from '@bindings/UserAction';
import {
	KeyedListeners,
	type LiveAsk,
	type LivePlan,
	type PermReq,
	type SessionListPatch,
	type SoftLimitBlock,
	type ToolBlock
} from './frames';

export type PermCb = (list: PermReq[]) => void;
/** Live AskUserQuestion for a session, or null when none is pending. */
export type AskCb = (ask: LiveAsk | null) => void;
/** Live plan prompt for a session, or null when none is pending. */
export type PlanCb = (plan: LivePlan | null) => void;
/** Live soft-limit block for a session, or null when none is active. */
export type SoftLimitCb = (sl: SoftLimitBlock | null) => void;
export type ToolBlockCb = (b: ToolBlock | null) => void;
/** The session's whole "needs you" list, empty when it has none. */
export type UserActionsCb = (list: UserAction[]) => void;

/** How long a replay waits for `prompts_replayed` or `prompts_synced` before
 * applying what it got. */
export const REPLAY_TIMEOUT_MS = 10_000;

interface Staged {
	perms: PermReq[];
	ask: LiveAsk | null;
	plan: LivePlan | null;
}

interface Replay extends Staged {
	timer: ReturnType<typeof setTimeout>;
}

interface Sync {
	sessions: Map<string, Staged>;
	timer: ReturnType<typeof setTimeout>;
}

const emptyStaged = (): Staged => ({ perms: [], ask: null, plan: null });

const PROMPT_FRAMES = new Set<ServerEvent['type']>([
	'permission_request',
	'permission_resolved',
	'ask_question',
	'ask_resolved',
	'plan_request',
	'plan_resolved'
]);

const samePerms = (a: PermReq[], b: PermReq[]) =>
	a.length === b.length && a.every((p, i) => p.request_id === b[i].request_id);

/** How prompt changes reach the session list. */
export interface PromptListHost {
	emitListPatch(p: SessionListPatch): void;
	markListDirty(): void;
}

/** Per-session prompts awaiting the user: permissions, questions, plans,
 * soft-limit and tool-call blocks. Not reactive; changes are pushed to the
 * per-session listeners. */
export class LivePrompts {
	/** pending permission prompts, keyed by session id; not reactive */
	private perms = new Map<string, PermReq[]>();
	/** pending AskUserQuestion, keyed by session id; not reactive */
	private asks = new Map<string, LiveAsk>();
	private plans = new Map<string, LivePlan>();
	private softLimits = new Map<string, SoftLimitBlock>();
	private toolBlocks = new Map<string, ToolBlock>();
	private userActions = new Map<string, UserAction[]>();
	private permCbs = new KeyedListeners<PermReq[]>();
	private askCbs = new KeyedListeners<LiveAsk | null>();
	private planCbs = new KeyedListeners<LivePlan | null>();
	private softLimitCbs = new KeyedListeners<SoftLimitBlock | null>();
	private toolBlockCbs = new KeyedListeners<ToolBlock | null>();
	private userActionCbs = new KeyedListeners<UserAction[]>();
	private replays = new Map<string, Replay>();
	private sync: Sync | null = null;

	constructor(private host: PromptListHost) {}

	/** Apply a prompt frame. Returns false for frames this does not own. */
	handleFrame(msg: ServerEvent): boolean {
		if (this.stage(msg)) return true;
		switch (msg.type) {
			case 'permission_request': {
				const { type: _, ...p } = msg;
				const list = this.perms.get(p.session_id) ?? [];
				if (!list.some((x) => x.request_id === p.request_id)) {
					this.setPerms(p.session_id, [...list, p]);
				}
				return true;
			}
			case 'permission_resolved':
				this.removePerm(msg.session_id, msg.request_id);
				return true;
			case 'ask_question': {
				this.setAsk(msg.session_id, {
					question: msg.question,
					questions: msg.questions ?? null,
					preamble: msg.preamble ?? null
				});
				return true;
			}
			case 'ask_resolved':
				this.setAsk(msg.session_id, null);
				return true;
			case 'plan_request': {
				this.setPlan(msg.session_id, { plan: msg.plan, preamble: msg.preamble ?? null });
				return true;
			}
			case 'plan_resolved':
				this.setPlan(msg.session_id, null);
				return true;
			case 'soft_limit_reached': {
				const { type: _, session_id, ...sl } = msg;
				this.setSoftLimit(session_id, sl);
				return true;
			}
			case 'tool_call_blocked': {
				this.setToolBlock(msg.session_id, { tool_name: msg.tool_name, rule: msg.rule });
				return true;
			}
			case 'user_actions':
				this.setUserActions(msg.session_id, msg.actions);
				return true;
			case 'soft_limit_cleared':
				this.setSoftLimit(msg.session_id, null);
				return true;
			default:
				return false;
		}
	}

	/** Collect the replay a subscribe sends aside and swap it in for the held
	 * prompts on `prompts_replayed`, so a still-pending prompt never blinks out. */
	beginReplay(sid: string) {
		this.cancelReplay(sid);
		const timer = setTimeout(() => this.commitReplay(sid), REPLAY_TIMEOUT_MS);
		this.replays.set(sid, { perms: [], ask: null, plan: null, timer });
	}

	cancelReplay(sid: string) {
		const replay = this.replays.get(sid);
		if (!replay) return;
		clearTimeout(replay.timer);
		this.replays.delete(sid);
	}

	private commitReplay(sid: string) {
		const replay = this.replays.get(sid);
		if (!replay) return;
		this.cancelReplay(sid);
		this.swap(sid, replay);
	}

	/** Collect the prompts the server replays on connect for every session, and
	 * on `prompts_synced` swap them in for all held ones: a prompt settled while
	 * the socket was down clears and one raised meanwhile appears. Sessions in
	 * their own subscribe replay are left to it. */
	beginSync() {
		if (this.sync) clearTimeout(this.sync.timer);
		const timer = setTimeout(() => this.commitSync(false), REPLAY_TIMEOUT_MS);
		this.sync = { sessions: new Map(), timer };
	}

	/** `complete` is false when the closing frame never came: what was staged is
	 * then only added, since a missing prompt proves nothing. */
	private commitSync(complete: boolean) {
		const sync = this.sync;
		if (!sync) return;
		clearTimeout(sync.timer);
		this.sync = null;
		const sids = new Set(sync.sessions.keys());
		if (complete) {
			for (const map of [this.perms, this.asks, this.plans]) for (const sid of map.keys()) sids.add(sid);
		}
		for (const sid of sids) {
			if (this.replays.has(sid)) continue;
			const staged = sync.sessions.get(sid) ?? emptyStaged();
			if (complete) this.swap(sid, staged);
			else this.merge(sid, staged);
		}
	}

	private swap(sid: string, staged: Staged) {
		if (!samePerms(this.perms.get(sid) ?? [], staged.perms)) this.setPerms(sid, staged.perms);
		if (staged.ask) this.setAsk(sid, staged.ask);
		else this.clearAsk(sid);
		if (staged.plan) this.setPlan(sid, staged.plan);
		else this.clearPlan(sid);
	}

	private merge(sid: string, staged: Staged) {
		const held = this.perms.get(sid) ?? [];
		const added = staged.perms.filter((p) => !held.some((x) => x.request_id === p.request_id));
		if (added.length) this.setPerms(sid, [...held, ...added]);
		if (staged.ask) this.setAsk(sid, staged.ask);
		if (staged.plan) this.setPlan(sid, staged.plan);
	}

	private staging(sid: string): Staged | undefined {
		const replay = this.replays.get(sid);
		if (replay || !this.sync) return replay;
		let staged = this.sync.sessions.get(sid);
		if (!staged) {
			staged = emptyStaged();
			this.sync.sessions.set(sid, staged);
		}
		return staged;
	}

	/** Route a frame into the replay staging its session. Resolutions also apply
	 * live: they are real changes, not part of the swap. */
	private stage(msg: ServerEvent): boolean {
		if (msg.type === 'prompts_replayed') {
			this.commitReplay(msg.session_id);
			return true;
		}
		if (msg.type === 'prompts_synced') {
			this.commitSync(true);
			return true;
		}
		if (!PROMPT_FRAMES.has(msg.type) || !('session_id' in msg)) return false;
		const replay = typeof msg.session_id === 'string' ? this.staging(msg.session_id) : undefined;
		if (!replay) return false;
		switch (msg.type) {
			case 'permission_request': {
				const { type: _, ...p } = msg;
				if (!replay.perms.some((x) => x.request_id === p.request_id)) replay.perms.push(p);
				return true;
			}
			case 'permission_resolved':
				replay.perms = replay.perms.filter((x) => x.request_id !== msg.request_id);
				this.removePerm(msg.session_id, msg.request_id);
				return true;
			case 'ask_question':
				replay.ask = {
					question: msg.question,
					questions: msg.questions ?? null,
					preamble: msg.preamble ?? null,
					replayed: true
				};
				return true;
			case 'ask_resolved':
				replay.ask = null;
				this.clearAsk(msg.session_id);
				return true;
			case 'plan_request':
				replay.plan = { plan: msg.plan, preamble: msg.preamble ?? null };
				return true;
			case 'plan_resolved':
				replay.plan = null;
				this.clearPlan(msg.session_id);
				return true;
			default:
				return false;
		}
	}

	removePerm(sid: string, requestId: string) {
		this.setPerms(
			sid,
			(this.perms.get(sid) ?? []).filter((x) => x.request_id !== requestId)
		);
	}

	// Gaining attention patches the list item in place (the client knows the
	// session just became blocked); losing it needs the server-derived bucket,
	// so that path falls back to the debounced refetch.
	private setPerms(id: string, list: PermReq[]) {
		this.perms.set(id, list);
		if (list.length > 0) {
			this.host.emitListPatch({ session_id: id, attention: 'needs_input', bucket: 'blocked' });
		} else {
			this.host.markListDirty();
		}
		this.permCbs.emit(id, list);
	}

	private setAsk(id: string, ask: LiveAsk | null) {
		if (ask === null) this.asks.delete(id);
		else this.asks.set(id, ask);
		if (ask) this.host.emitListPatch({ session_id: id, attention: 'needs_input', bucket: 'blocked' });
		else this.host.markListDirty();
		this.askCbs.emit(id, ask);
	}

	private setPlan(id: string, plan: LivePlan | null) {
		if (plan === null) this.plans.delete(id);
		else this.plans.set(id, plan);
		if (plan) this.host.emitListPatch({ session_id: id, attention: 'needs_input', bucket: 'blocked' });
		else this.host.markListDirty();
		this.planCbs.emit(id, plan);
	}

	private setSoftLimit(id: string, sl: SoftLimitBlock | null) {
		if (sl === null) this.softLimits.delete(id);
		else this.softLimits.set(id, sl);
		this.host.markListDirty();
		this.softLimitCbs.emit(id, sl);
	}

	/** A blocking item makes the session need the user exactly the way a
	 * permission prompt does, so it takes the same attention patch — that is what
	 * drives the notification and the title badge. */
	setUserActions(id: string, list: UserAction[]) {
		this.userActions.set(id, list);
		if (list.some((a) => a.status === 'open' && a.blocking)) {
			this.host.emitListPatch({ session_id: id, attention: 'needs_input', bucket: 'blocked' });
		} else {
			this.host.markListDirty();
		}
		this.userActionCbs.emit(id, list);
	}

	/** Register a "needs you" listener for a session. Fires with the current list
	 * immediately and on every change. Returns an unsubscribe fn. */
	onUserActions(id: string, cb: UserActionsCb): () => void {
		const off = this.userActionCbs.add(id, cb);
		cb(this.userActions.get(id) ?? []);
		return off;
	}

	private setToolBlock(id: string, b: ToolBlock | null) {
		if (b === null) this.toolBlocks.delete(id);
		else this.toolBlocks.set(id, b);
		this.toolBlockCbs.emit(id, b);
	}

	/** Current pending permission count for a session (read in list templates;
	 * the list re-derives on changeTick, which `setPerms` bumps). */
	pendingCount(id: string): number {
		return this.perms.get(id)?.length ?? 0;
	}

	/** Register a pending-permissions listener for a session. Fires with the
	 * current list immediately and on every change. Returns an unsubscribe fn. */
	onPerms(id: string, cb: PermCb): () => void {
		const off = this.permCbs.add(id, cb);
		cb(this.perms.get(id) ?? []);
		return off;
	}

	/** Register a live AskUserQuestion listener for a session. Fires with the
	 * current pending question (or null) immediately and on every change.
	 * Returns an unsubscribe fn. */
	onAsk(id: string, cb: AskCb): () => void {
		const off = this.askCbs.add(id, cb);
		cb(this.asks.get(id) ?? null);
		return off;
	}

	/** Clear any live pending question for a session (e.g. after the user
	 * answers, before the daemon's resolution event arrives). */
	clearAsk(id: string) {
		if (this.asks.has(id)) this.setAsk(id, null);
	}

	/** Register a live plan-prompt listener for a session. Fires with
	 * the current pending plan (or null) immediately and on every change.
	 * Returns an unsubscribe fn. */
	onPlan(id: string, cb: PlanCb): () => void {
		const off = this.planCbs.add(id, cb);
		cb(this.plans.get(id) ?? null);
		return off;
	}

	/** Clear any live pending plan for a session (e.g. after the user answers,
	 * before the daemon's resolution event arrives). */
	clearPlan(id: string) {
		if (this.plans.has(id)) this.setPlan(id, null);
	}

	/** Register a live soft-limit listener for a session. Fires with
	 * the current block (or null) immediately and on every change. Returns an
	 * unsubscribe fn. Mirrors `onAsk`/`onPlan` so the banner keeps its state in
	 * component-local `$state`, never reading a keyed `$state` off this singleton
	 * via `$derived`. */
	onSoftLimit(id: string, cb: SoftLimitCb): () => void {
		const off = this.softLimitCbs.add(id, cb);
		cb(this.softLimits.get(id) ?? null);
		return off;
	}

	/** Latest tool-call block for a session, until dismissed. Fires with the
	 * current one immediately. */
	onToolBlock(id: string, cb: ToolBlockCb): () => void {
		const off = this.toolBlockCbs.add(id, cb);
		cb(this.toolBlocks.get(id) ?? null);
		return off;
	}

	dismissToolBlock(id: string) {
		if (this.toolBlocks.has(id)) this.setToolBlock(id, null);
	}

	/** Clear any live soft-limit block for a session (e.g. immediately after the
	 * user switches accounts, before the server's `soft_limit_cleared` arrives). */
	clearSoftLimit(id: string) {
		if (this.softLimits.has(id)) this.setSoftLimit(id, null);
	}
}
