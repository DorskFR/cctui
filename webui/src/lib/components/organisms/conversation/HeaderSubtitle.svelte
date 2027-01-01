<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import type { GuardStepState } from '@bindings/GuardStepState';
	import { Badge, Icon, Text, WorkingDir } from '@dorsk/tsumikit';
	import GuardStepChip from '#lib/components/molecules/GuardStepChip.svelte';
	import { headerTitleOf } from '#lib/sessionName.ts';
	import { startedById } from '#lib/followup.ts';
	import { refusedCount, stuckText } from '#lib/guardRefusals.ts';
	import GuardRefusals from './GuardRefusals.svelte';
	import SessionOrigin from './SessionOrigin.svelte';
	import { statusBadgeTone } from '#lib/format.ts';
	import { sessionEnd, sessionEndTitle } from '#lib/sessionEnd.ts';
	import { branchOf } from '../../../../routes/sessions/sessions.logic';
	import { guardOff } from '#lib/tool-guard-bypass.logic.ts';
	import { useSessionActions } from '#lib/queries/index.ts';
	import { ws } from '#lib/ws.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		session,
		archived,
		collapsed,
		showStatusBadge
	}: {
		session: SessionListItem;
		archived: boolean;
		/** Narrow header: one plain line instead of the branch and cwd chips. */
		collapsed: boolean;
		showStatusBadge: boolean;
	} = $props();

	const end = $derived(sessionEnd(session));
	const branch = $derived(branchOf(session));
	const startedBy = $derived(startedById(session));
	const stuck = $derived(session.guard_stuck && !collapsed ? stuckText(session.guard_stuck) : null);
	const showDir = $derived(headerTitleOf(session) !== session.working_dir);
	const machine = $derived(session.machine_name || session.machine_id.slice(0, 8));
	const subLine = $derived(
		// The one narrow line has no room for more beside who started it.
		(startedBy
			? [machine]
			: [
					machine,
					branch,
					showDir ? session.working_dir.split('/').filter(Boolean).pop() : null
				]
		)
			.filter(Boolean)
			.join(' · ')
	);

	// Workflow-guard step: seeded by one HTTP read, then live off the socket.
	// The pod's guard stays authoritative; a request is answered by its verdict.
	const sessionActions = useSessionActions();
	let guardStep = $state<GuardStepState | null>(null);
	let guardBusy = $state(false);
	let listing = $state(false);
	const over = $derived(!!session.ended_at);
	const mayMove = $derived(!archived && !over);
	const refused = $derived(refusedCount(guardStep?.calls));
	$effect(() => {
		const id = session.id;
		// Once it is over the read answers with what its transcript keeps.
		void over;
		guardStep = ws.guardStep(id);
		const off = ws.onGuardStep(id, (ev) => (guardStep = ev.state));
		ws.seedGuardStep(id, sessionActions.guardStep(id)).catch(() => {});
		return off;
	});
	async function requestGuardTransition(step: string) {
		guardBusy = true;
		try {
			const res = await sessionActions.guardTransition(session.id, step);
			const ack = await ws.awaitCommand(res.command_id, 30_000);
			if (ack.ok) toasts.ok(m.guard_step_moved({ step }));
			else if (ack.timedOut) toasts.info(m.guard_step_unconfirmed());
			else toasts.error(m.guard_step_refused({ error: ack.error ?? '?' }));
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			guardBusy = false;
		}
	}
</script>

<div class="tsub" class:collapsed data-journey="head-meta">
	{#if showStatusBadge}<Badge tone={statusBadgeTone(session.status)}>{session.status}</Badge>{/if}
	{#if end}<Badge tone={end.tone} title={sessionEndTitle(end)} style={end.muted ? 'opacity:0.6' : undefined}>{end.label}</Badge>{/if}
	{#if stuck}<span class="stuck" title={stuck} data-journey="guard-stuck">{stuck}</span>{/if}
	{#if collapsed}
		<span class="subtext" title={[subLine, session.working_dir].join('\n')}
			><Text variant="code" size="xs" tone="muted" truncate>{subLine}</Text></span
		>
	{:else}
		<span class="machine" title={machine}><Text variant="code" size="xs" tone="muted" truncate>{machine}</Text></span>
		{#if branch}
			<span class="branch">
				<Badge mono title={m.sessions_branch_title({ branch })} style="display:inline-flex;align-items:center;gap:0.25em;min-width:0;max-width:100%">
					<Icon name="git-branch" size={12} label={m.sessions_branch_label()} />
					<span class="ellipsis">{branch}</span>
				</Badge>
			</span>
		{/if}
		{#if showDir}
			<span class="cwd">
				<WorkingDir
					path={session.working_dir}
					copy
					shrink
					minLeaf={8}
					title={m.sessions_workdir_copy_title({ path: session.working_dir })}
				/>
			</span>
		{/if}
	{/if}
	{#if startedBy}<SessionOrigin by={startedBy} />{/if}
	{#if guardStep && (!over || refused > 0)}
		<GuardStepChip
			step={guardStep}
			disabled={guardBusy}
			compact={collapsed}
			ontransition={mayMove ? requestGuardTransition : undefined}
			onrefusals={() => (listing = true)}
		/>
	{/if}
	{#if guardOff(session)}
		<Badge tone="warn" shrink={false} title={m.tool_guard_badge_title()} data-testid="tool-guard-off"
			>{m.tool_guard_badge()}</Badge
		>
	{/if}
</div>

{#if listing && guardStep && (collapsed || refused > 0)}
	<GuardRefusals
		state={guardStep}
		withStep={collapsed}
		busy={guardBusy}
		ontransition={mayMove ? requestGuardTransition : undefined}
		onclose={() => (listing = false)}
	/>
{/if}

<style>
	/* One line, never wrapping: the cwd abbreviates, then the branch gives way. */
	.tsub {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
		overflow: hidden;
		font-size: var(--fs-xs);
		white-space: nowrap;
	}
	.tsub.collapsed {
		/* The hit box of the guard's chip is taller than the line. */
		overflow: clip visible;
		gap: var(--sp-1);
	}
	.subtext,
	.machine,
	.branch,
	.cwd {
		display: inline-flex;
		min-width: 0;
		overflow: hidden;
	}
	/* It takes the folder's room. */
	.tsub:has(.stuck) .cwd {
		display: none;
	}
	.stuck {
		flex: 0 1 auto;
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		color: var(--warn);
	}
	.subtext {
		flex: 0 1 auto;
	}
	.collapsed .subtext {
		flex-shrink: 4;
	}
	.machine {
		flex: 0 0 auto;
		max-width: 10rem;
	}
	.branch {
		flex: 0 3 auto;
		max-width: 14rem;
	}
	.cwd {
		flex: 0 1 auto;
	}
	.ellipsis {
		min-width: 0;
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}
</style>
