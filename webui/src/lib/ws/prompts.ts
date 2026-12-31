import type { ServerEvent } from '@bindings/ServerEvent';
import type { UserAction } from '@bindings/UserAction';
import {
	Slot,
	type LiveAsk,
	type LivePlan,
	type PermReq,
	type SessionListPatch,
	type SoftLimitBlock,
	type ToolBlock
} from './frames';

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
	private perms = this.slot<PermReq[]>([], (list) => list.length > 0);
	private asks = this.slot<LiveAsk | null>(null, (ask) => ask !== null);
	private plans = this.slot<LivePlan | null>(null, (plan) => plan !== null);
	private softLimits = this.slot<SoftLimitBlock | null>(null, () => false);
	private toolBlocks = new Slot<ToolBlock | null>(null);
	/** A blocking item makes the session need the user exactly the way a
	 * permission prompt does, so it takes the same attention patch — that is what
	 * drives the notification and the title badge. */
	private userActions = this.slot<UserAction[]>([], (list) =>
		list.some((a) => a.status === 'open' && a.blocking)
	);

	onPerms = this.perms.on;
	onAsk = this.asks.on;
	onPlan = this.plans.on;
	onSoftLimit = this.softLimits.on;
	/** Latest tool-call block for a session, until dismissed. */
	onToolBlock = this.toolBlocks.on;
	onUserActions = this.userActions.on;
	setUserActions = this.userActions.set;
	/** The user answered or switched accounts: clear before the daemon's
	 * resolution event arrives. */
	clearAsk = this.asks.clear;
	clearPlan = this.plans.clear;
	clearSoftLimit = this.softLimits.clear;
	dismissToolBlock = this.toolBlocks.clear;

	private replays = new Map<string, Replay>();
	private sync: Sync | null = null;

	constructor(private host: PromptListHost) {}

	/** Apply a prompt frame. Returns false for frames this does not own. */
	handleFrame(msg: ServerEvent): boolean {
		if (this.stage(msg)) return true;
		switch (msg.type) {
			case 'permission_request': {
				const { type: _, ...p } = msg;
				const list = this.perms.get(p.session_id);
				if (!list.some((x) => x.request_id === p.request_id)) {
					this.perms.set(p.session_id, [...list, p]);
				}
				return true;
			}
			case 'permission_resolved':
				this.removePerm(msg.session_id, msg.request_id);
				return true;
			case 'ask_question': {
				this.asks.set(msg.session_id, {
					question: msg.question,
					questions: msg.questions ?? null,
					preamble: msg.preamble ?? null,
					prompt_id: msg.prompt_id
				});
				return true;
			}
			case 'ask_resolved':
				this.asks.set(msg.session_id, null);
				return true;
			case 'plan_request': {
				this.plans.set(msg.session_id, { plan: msg.plan, preamble: msg.preamble ?? null, prompt_id: msg.prompt_id });
				return true;
			}
			case 'plan_resolved':
				this.plans.set(msg.session_id, null);
				return true;
			case 'soft_limit_reached': {
				const { type: _, session_id, ...sl } = msg;
				this.softLimits.set(session_id, sl);
				return true;
			}
			case 'tool_call_blocked': {
				this.toolBlocks.set(msg.session_id, { tool_name: msg.tool_name, rule: msg.rule });
				return true;
			}
			case 'user_actions':
				this.setUserActions(msg.session_id, msg.actions);
				return true;
			case 'soft_limit_cleared':
				this.softLimits.set(msg.session_id, null);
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
		if (!samePerms(this.perms.get(sid), staged.perms)) this.perms.set(sid, staged.perms);
		if (staged.ask) this.asks.set(sid, staged.ask);
		else this.clearAsk(sid);
		if (staged.plan) this.plans.set(sid, staged.plan);
		else this.clearPlan(sid);
	}

	private merge(sid: string, staged: Staged) {
		const held = this.perms.get(sid);
		const added = staged.perms.filter((p) => !held.some((x) => x.request_id === p.request_id));
		if (added.length) this.perms.set(sid, [...held, ...added]);
		if (staged.ask) this.asks.set(sid, staged.ask);
		if (staged.plan) this.plans.set(sid, staged.plan);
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
					prompt_id: msg.prompt_id,
					replayed: true
				};
				return true;
			case 'ask_resolved':
				replay.ask = null;
				this.clearAsk(msg.session_id);
				return true;
			case 'plan_request':
				replay.plan = { plan: msg.plan, preamble: msg.preamble ?? null, prompt_id: msg.prompt_id };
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
		this.perms.set(
			sid,
			this.perms.get(sid).filter((x) => x.request_id !== requestId)
		);
	}

	/** Gaining attention patches the list item in place (the client knows the
	 * session just became blocked); losing it needs the server-derived bucket,
	 * so that path falls back to the debounced refetch. */
	private slot<T>(empty: T, blocks: (value: T) => boolean): Slot<T> {
		return new Slot<T>(empty, (id, value) => {
			if (blocks(value)) {
				this.host.emitListPatch({ session_id: id, attention: 'needs_input', bucket: 'blocked' });
			} else {
				this.host.markListDirty();
			}
		});
	}

	/** Current pending permission count for a session (read in list templates;
	 * the list re-derives on changeTick, which a change of `perms` bumps). */
	pendingCount = (id: string): number => this.perms.get(id).length;
}
