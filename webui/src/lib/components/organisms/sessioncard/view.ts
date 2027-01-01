import type { Label } from '@bindings/Label';
import type { SessionListItem } from '@bindings/SessionListItem';
import { escapeHtml } from '#lib/markdown.ts';
import { m } from '#lib/paraglide/messages.js';
import { stuckShort } from '#lib/guardRefusals.ts';
import { highlightTerms } from '#lib/search.ts';
import { type SessionEnd, sessionEnd } from '#lib/sessionEnd.ts';
import { displayNameOf } from '#lib/sessionName.ts';
import { outcomeBucket, outcomeHeadline } from '#lib/outcome.ts';
import { messageText } from '#lib/messageText.ts';
import { firstMessageWaits } from '../conversation/silentStart';
import {
	type ToolActivity,
	branchOf,
	isStaleWorking,
	remoteOf,
	toolActivity
} from '../../../../routes/sessions/sessions.logic';

export type SubagentToggle = {
	key: string;
	count: number;
	running: number;
	open: boolean;
	label: string;
	ontoggle: () => void;
};

export type PrLink = { href: string; label: string };

export type Rail = 'attention' | 'working' | 'failed' | null;

export interface SessionView {
	s: SessionListItem;
	child: boolean;
	showMachine: boolean;
	title: string;
	lastMsg: string | null;
	snippetHtml: string | null;
	now: number;
	stale: boolean;
	act: ToolActivity;
	livenessClass: string;
	needsInput: boolean;
	/** Launched with a message that has not been taken for a minute. */
	unheard: boolean;
	/** The call the workflow guard refuses again and again, in words. */
	stuck: string | null;
	rail: Rail;
	end: SessionEnd | null;
	showStatusBadge: boolean;
	branch: string | null;
	remote: string | null;
	prLinks: PrLink[];
	rollup: { tokens: number; count: number } | null;
	pendingCount: number;
	unreadCount: number;
	draft: boolean;
	draftLaunching: boolean;
	/** Scheduled draft: when it is due, and the last launch failure if any. */
	scheduled: ScheduledLaunch | null;
}

export type ScheduledLaunch = { at: Date; error: string | null };

/** A draft's queued launch, `null` when it is not scheduled. */
export function scheduledLaunchOf(s: SessionListItem): ScheduledLaunch | null {
	if (!s.launch_at) return null;
	const at = new Date(s.launch_at);
	if (Number.isNaN(at.getTime())) return null;
	return { at, error: s.launch_error ?? null };
}

export interface SessionActions {
	selectable: boolean;
	selected: boolean;
	subagentToggles: SubagentToggle[];
	onTogglePin?: (s: SessionListItem) => void;
	showLabels: boolean;
	labelEditable: boolean;
	allLabels: Label[];
	onCreateLabel?: (name: string, color: string) => Promise<Label>;
	onAttachLabel?: (id: string, labelId: string) => void | Promise<void>;
	onDetachLabel?: (id: string, labelId: string) => void | Promise<void>;
	onUpdateLabel?: (labelId: string, patch: { name?: string; color?: string }) => Promise<Label>;
	onDeleteLabel?: (labelId: string) => void | Promise<void>;
	onLaunch?: (s: SessionListItem) => void;
	onEdit?: (s: SessionListItem) => void;
	onDiscard?: (s: SessionListItem) => void;
	onCancelSchedule?: (s: SessionListItem) => void;
}

export interface NeedsYou {
	/** Open items on the session itself. */
	count: number;
	/** Open items on its subagents, rolled up. */
	child: number;
	blocking: boolean;
}

/**
 * The "needs you: N" indicator for a card, or `null` when nothing is open.
 * A child's blocking item counts too: a parent following a child has to see
 * that the child is stopped on the user.
 */
export function needsYouOf(s: SessionListItem): NeedsYou | null {
	const c = s.user_actions;
	if (!c || (c.open === 0 && c.child_open === 0)) return null;
	return {
		count: c.open,
		child: c.child_open,
		blocking: c.blocking > 0 || c.child_blocking > 0
	};
}

/** The card's context chip counts, `null` when the session carries none. */
export function prLinksOf(s: SessionListItem): PrLink[] {
	return (s.pr_links ?? []).map((href) => {
		const parts = href.replace(/\/+$/, '').split('/');
		const i = parts.findIndex((p) => p === 'pull' || p === 'pulls');
		const label =
			i >= 2 && parts[i + 1] ? `${parts[i - 2]}/${parts[i - 1]}#${parts[i + 1]}` : href;
		return { href, label };
	});
}

export function railOf(
	s: SessionListItem,
	needsInput: boolean,
	stale: boolean,
	end: SessionEnd | null = null
): Rail {
	if (needsInput) return 'attention';
	if ((end?.tone === 'danger' || end?.tone === 'warn') && !end.muted) return 'failed';
	if (s.status === 'archived' || s.status === 'draft' || stale) return null;
	return s.bucket === 'working' ? 'working' : null;
}

export const RAILS = {
	attention: 'var(--attention-bar)',
	working: 'var(--ok)',
	failed: 'var(--danger)'
} as const;

/** A list row's left bar: subagent, then status, then the color-by hue. */
export function rowBarOf(rail: Rail, child: boolean, accentHue: number | null): string {
	if (child) return 'color-mix(in srgb, var(--info) 55%, transparent)';
	if (rail === 'attention' || rail === 'failed') return RAILS[rail];
	return accentHue != null ? `hsl(${accentHue} var(--mach-border-sl))` : 'transparent';
}

export function projectOf(workingDir: string): string {
	return workingDir.split('/').filter(Boolean).pop() ?? '';
}

export function livenessClassOf(s: SessionListItem, stale: boolean): string {
	if (s.hibernated) return 'dot-hibernated';
	if (stale || s.liveness === 'stale') return 'dot-stale';
	return s.liveness === 'active' ? 'dot-active' : 'dot-dead';
}

// Subagents inherit the parent's working dir, so nameless children get the
// short id instead of the dir basename every sibling would share.
export function titleOf(s: SessionListItem, child: boolean): string {
	const dirName = s.working_dir.split('/').filter(Boolean).pop() || '';
	return displayNameOf(s) || (child ? s.id.slice(0, 6) : dirName || s.id);
}

export function statusLabel(st: string): string {
	switch (st) {
		case 'new':
			return m.sessions_status_new();
		case 'archived':
			return m.sessions_status_archived();
		case 'active':
			return m.sessions_status_active();
		case 'inactive':
			return m.sessions_status_inactive();
		case 'dead':
			return m.sessions_status_dead();
		case 'draft':
			return m.sessions_status_draft();
		case 'queued':
			return m.sessions_status_queued();
		default:
			return st;
	}
}

export function queuedMachineOf(s: SessionListItem): string | null {
	return s.status === 'queued' ? s.machine_name || s.machine_id : null;
}

export function buildView(
	s: SessionListItem,
	opts: {
		child: boolean;
		showMachine: boolean;
		now: number;
		preview: string | null;
		highlight: string[];
		subagentCost: { tokens: number; count: number } | null;
		pendingCount: number;
		unreadCount: number;
		draft: boolean;
		draftLaunching: boolean;
	}
): SessionView {
	const stale = isStaleWorking(s, opts.now);
	const needsInput = s.attention === 'needs_input' && s.status !== 'archived';
	const unheard = firstMessageWaits(s, opts.now);
	const end = sessionEnd(s);
	return {
		s,
		child: opts.child,
		showMachine: opts.showMachine,
		title: titleOf(s, opts.child),
		lastMsg:
			opts.preview ??
			(outcomeBucket(s) === 'working' ? null : outcomeHeadline(s.latest_outcome)) ??
			messageText(s.last_message_text),
		snippetHtml:
			s.match_snippet && opts.highlight.length
				? highlightTerms(escapeHtml(s.match_snippet), opts.highlight)
				: null,
		now: opts.now,
		stale,
		act: toolActivity(s, opts.now),
		livenessClass: livenessClassOf(s, stale),
		needsInput,
		unheard,
		stuck: s.guard_stuck && !s.match_snippet ? stuckShort(s.guard_stuck) : null,
		rail: railOf(s, needsInput || unheard, stale, end),
		end,
		showStatusBadge: s.status === 'new',
		branch: branchOf(s),
		remote: remoteOf(s),
		prLinks: prLinksOf(s),
		rollup: opts.subagentCost && opts.subagentCost.count > 0 ? opts.subagentCost : null,
		pendingCount: opts.pendingCount,
		unreadCount: s.bucket === 'done' ? 0 : opts.unreadCount,
		draft: opts.draft,
		draftLaunching: opts.draftLaunching,
		scheduled: scheduledLaunchOf(s)
	};
}
