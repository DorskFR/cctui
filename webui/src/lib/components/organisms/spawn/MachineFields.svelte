<script lang="ts">
	import type { Snippet } from 'svelte';
	// The "Machine" branch of the spawn form: where (machine badge · cwd ·
	// branch), the session name, and the prompt. The harness / account / model /
	// effort / permission knobs come from the selected profile (ProfileList).
	import type { MachineResourcesRow } from '@bindings/MachineResourcesRow';
	import { useGitInfo } from '#lib/queries/index.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import PromptField from '#lib/components/organisms/PromptField.svelte';
	import type { PromptAttachments } from '#lib/promptAttachments.svelte.ts';
	import type { GitInfo } from '@bindings/GitInfo';
	import MachinePicker from '#lib/components/molecules/MachinePicker.svelte';
	import NoMachinesHint from './NoMachinesHint.svelte';
	import {
		Field,
		FilterInput,
		Icon,
		Input,
		Kbd,
		WorkingDir,
		type Query
	} from '@dorsk/tsumikit';
	import { makeCwdSchema, dirFromQuery } from './cwdSchema';
	import { fsLiveness, gitBadge, makeGitInfoWatcher } from './cwdGitInfo';
	import type { CwdCheck } from './cwdCheck';
	import type { Form } from './types';
	import { m } from '#lib/paraglide/messages.js';
	import { promptHistory } from '#lib/drafts.ts';
	import { HistoryNav } from '#lib/historyNav.ts';
	import PromptHistoryMenu from '#lib/components/molecules/PromptHistoryMenu.svelte';
	import RedactedChips from '#lib/components/organisms/conversation/RedactedChips.svelte';

	let {
		form = $bindable(),
		machines,
		recentDirs,
		onsubmit,
		att,
		promptEl = $bindable(null),
		cwdCheck = 'unknown',
		machineName = '',
		promptTools,
		promptToolsWide = false
	}: {
		form: Form;
		machines: MachineResourcesRow[];
		recentDirs: string[];
		onsubmit?: () => void;
		att?: PromptAttachments;
		promptEl?: HTMLTextAreaElement | null;
		cwdCheck?: CwdCheck;
		machineName?: string;
		promptTools?: Snippet;
		promptToolsWide?: boolean;
	} = $props();

	let revealed = $state<ReadonlySet<string>>(new Set());

	const nav = new HistoryNav({
		list: () => promptHistory.get(),
		value: () => form.prompt,
		setValue: (v) => (form.prompt = v),
		el: () => promptEl
	});

	const browsable = $derived(hasFeature('files'));
	// The machine picker and the path share one control; `form.working_dir` is
	// the source of truth and the field's bare value mirrors it both ways,
	// `lastDir` tracking what the field holds so the two syncs never loop.
	const cwdSchema = makeCwdSchema(
		() => (liveness === 'offline' || !browsable ? '' : form.machine_id),
		() => recentDirs,
		m.spawn_cwd_label()
	);
	// svelte-ignore state_referenced_locally
	let cwdRaw = $state(form.working_dir);
	// svelte-ignore state_referenced_locally
	let lastDir = form.working_dir;
	function onCwdChange(q: Query) {
		const dir = dirFromQuery(q);
		// The input re-emits its unchanged query on mount and on rerenders; only
		// a real move away from what the field held is a user edit.
		if (dir === lastDir) return;
		lastDir = dir;
		form.working_dir = dir;
	}
	$effect(() => {
		const dir = form.working_dir;
		if (dir !== lastDir) {
			lastDir = dir;
			cwdRaw = dir;
		}
	});

	const fetchGitInfo = useGitInfo();
	let cwdGit = $state<GitInfo | null>(null);
	const cwdBadge = $derived(gitBadge(cwdGit));
	const gitWatcher = makeGitInfoWatcher(fetchGitInfo, (info) => (cwdGit = info));
	const liveness = $derived(fsLiveness(machines.find((mc) => mc.machine_id === form.machine_id)));
	$effect(() => {
		gitWatcher.update(browsable ? form.machine_id : '', form.working_dir, liveness);
		return gitWatcher.cancel;
	});
	const cwdBadgeTitle = $derived.by(() => {
		if (!cwdBadge) return '';
		if (cwdBadge.sha) return m.spawn_cwd_detached_title({ sha: cwdBadge.sha });
		if (cwdBadge.worktree) return m.spawn_cwd_worktree_title({ branch: cwdBadge.text });
		return m.spawn_cwd_branch_title({ branch: cwdBadge.text });
	});
</script>

{#if machines.length === 0}
	<NoMachinesHint />
{/if}

<div class="where" data-journey="where">
	<Field
		label={m.spawn_cwd_label()}
		for="sp-cwd"
		error={cwdCheck === 'missing' ? m.spawn_cwd_missing({ machine: machineName }) : undefined}
		hint={cwdCheck === 'offline' ? m.spawn_cwd_offline({ machine: machineName }) : undefined}
	>
		<FilterInput
			id="sp-cwd"
			key="cwd"
			schema={cwdSchema}
			bind:value={cwdRaw}
			icon={null}
			showClear={false}
			placeholder="/home/user/project"
			title={form.working_dir || undefined}
			onchange={onCwdChange}
		>
			{#snippet inline()}
				<MachinePicker bind:value={form.machine_id} {machines} label={m.spawn_machine_label()} />
			{/snippet}
			{#snippet display()}
				<WorkingDir path={form.working_dir} shrink minLeaf={12} />
			{/snippet}
		</FilterInput>
	</Field>
	<!-- Always one line tall so the form doesn't jump when a branch resolves. -->
	<span class="branch" title={cwdBadge ? cwdBadgeTitle : undefined}>
		{#if cwdBadge}
			<Icon name="fork" size={12} label={m.sessions_branch_label()} />
			<span class="truncate">{cwdBadge.text}{cwdBadge.worktree ? ` · ${m.spawn_cwd_worktree_badge()}` : ''}</span>
		{/if}
	</span>
</div>

<Input
	data-journey="label"
	id="sp-name"
	aria-label={m.spawn_session_name_aria()}
	placeholder={m.spawn_session_label_placeholder()}
	bind:value={form.name}
/>

<Field for="sp-prompt">
	{#snippet hint()}
		<span class="chord-hint"><Kbd keys="mod+enter" /> {m.spawn_submit_hint_spawn()}</span>
	{/snippet}
	<div class="prompt-head">
		<PromptHistoryMenu
			onpick={(v) => {
				nav.recall(v);
				promptEl?.focus();
			}}
		/>
		<label class="prompt-label" for="sp-prompt">{m.spawn_prompt_label()}</label>
		{#if promptTools}<span class="prompt-tools" class:wide={promptToolsWide}>{@render promptTools()}</span>{/if}
	</div>
	<PromptField
		{att}
		bind:value={form.prompt}
		bind:el={promptEl}
		data-journey="prompt"
		id="sp-prompt"
		{revealed}
		rows={10}
		placeholder={m.spawn_prompt_placeholder()}
		resize="bottom"
		submitOn="mod-enter"
		onsubmit={() => onsubmit?.()}
		onkeydown={(e: KeyboardEvent) => {
			nav.handleKey(e);
		}}
	/>
	<RedactedChips text={form.prompt} bind:revealed />
</Field>

<style>
	.prompt-head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-1) var(--sp-2);
		min-height: var(--box-sm);
	}
	.prompt-label {
		white-space: nowrap;
		font-size: var(--fs-sm);
		font-weight: var(--fw-medium);
		color: var(--text-muted);
	}
	.where {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		min-width: 0;
	}
	.branch {
		display: inline-flex;
		align-items: center;
		gap: 0.25em;
		min-height: 1.25rem;
		min-width: 0;
		max-width: 100%;
		padding: 0 var(--sp-1);
		font-family: var(--font-mono);
		font-size: var(--fs-xs);
		color: var(--text-faint);
	}
	.truncate {
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}
	@media (pointer: coarse) {
		.chord-hint {
			display: none;
		}
	}
	.prompt-tools {
		display: inline-flex;
		align-items: center;
		margin-inline-start: auto;
	}
	.prompt-tools.wide {
		flex-basis: 100%;
		margin-inline-start: 0;
	}
</style>
