<script lang="ts">
	import { Button, Callout, FileButton, Icon, SplitButton } from '@dorsk/tsumikit';
	import { on } from 'svelte/events';
	import { m } from '#lib/paraglide/messages.js';
	import { harnessModelsFallback } from '#lib/domainTables.ts';
	import SharingConfirmModal from './SharingConfirmModal.svelte';
	import AccountBadge from './AccountBadge.svelte';
	import { badgeLook } from './accountBadge';
	import type { SpawnForm } from './spawnForm.svelte';
	import type { SpawnSchedule } from './spawnSchedule.svelte';

	let { sf, schedule }: { sf: SpawnForm; schedule: SpawnSchedule } = $props();

	// The kit's buttons take no margin prop; the primary is pushed to the end of
	// the row, and to the end of its own line once the row wraps.
	const PRIMARY_END = 'margin-inline-start: auto';
	const CHORD = 'Control+Enter Meta+Enter';

	// A phone keyboard shrinks the visual viewport and pushes the profile card
	// and the add-ons row out of view; below this height the footer repeats them.
	const SHORT_VIEWPORT_PX = 600;
	let viewportHeight = $state(Number.POSITIVE_INFINITY);
	$effect(() => {
		const vv = window.visualViewport;
		const measure = () => (viewportHeight = vv?.height ?? window.innerHeight);
		measure();
		const offs = vv ? [on(vv, 'resize', measure)] : [];
		offs.push(on(window, 'resize', measure));
		return () => offs.forEach((off) => off());
	});
	const short = $derived(viewportHeight < SHORT_VIEWPORT_PX && sf.target === 'machine');
	const spec = $derived(sf.canUseProfiles ? sf.profileSpec : null);
	const badge = $derived(spec ? badgeLook(spec, sf.allAccounts, sf.allPools) : null);
	const model = $derived.by(() => {
		const alias = spec?.model_alias;
		if (!spec || !alias) return m.spawn_model_default();
		if (spec.harness === 'codex') return alias;
		return harnessModelsFallback('claude-code').models.find((x) => x.v === alias)?.label ?? alias;
	});

	function showProfiles() {
		document.querySelector('[data-journey="profiles"]')?.scrollIntoView({ block: 'center', behavior: 'smooth' });
	}
</script>

<SharingConfirmModal answer={sf.sharingAnswer} />

<div class="spawn-foot">
	{#if sf.spawnFailure}
		<Callout tone="danger" title={m.spawn_failure_inline()}>
			<pre class="spawn-failure-detail">{sf.spawnFailure}</pre>
		</Callout>
	{/if}
	{#if short && (badge || sf.canAttach)}
		<div class="foot-reminder">
			{#if badge}
				<button
					type="button"
					class="reminder"
					data-journey="footer-profile"
					title={m.l6_footer_profile_title()}
					aria-label={m.l6_footer_profile_aria({ model })}
					onclick={showProfiles}
				>
					<AccountBadge look={badge} size="row" />
					<span class="reminder-model">{model}</span>
				</button>
			{/if}
			{#if sf.canAttach}
				<span data-journey="footer-files">
					<FileButton
						label={m.spawn_add_files()}
						icon="plus"
						variant="ghost"
						size="sm"
						multiple
						onfiles={sf.att.add}
					/>
				</span>
			{/if}
		</div>
	{/if}
	<div class="foot-row">
		<div class="foot-quiet">
			<Button variant="ghost" size="sm" onclick={sf.clearForm}>{m.spawn_clear()}</Button>
			{#if sf.target === 'machine' && sf.canDraft}
				<Button
					data-journey="draft"
					variant="ghost"
					size="sm"
					disabled={sf.busy || !sf.draftValid}
					title={sf.disabledReason}
					onclick={sf.submitDraft}
				>
					{m.spawn_draft()}
				</Button>
			{/if}
		</div>
		<!-- With no machines only a plain Button can carry the disabled reason as its own title. -->
		{#if sf.target === 'machine' && !sf.noMachines}
			<SplitButton
				data-journey="submit"
				variant="primary"
				caret="half"
				style={PRIMARY_END}
				placement="top-end"
				label={m.spawn_schedule_menu()}
				items={schedule.items}
				loading={sf.busy}
				disabled={sf.busy || !sf.valid}
				title={sf.disabledReason}
				primaryProps={{ 'aria-keyshortcuts': CHORD }}
				onclick={sf.submit}
			>
				{#if sf.form.auto_archive}
					<span class="archive-mark" data-journey="auto-archive-on">
						<Icon name="archive" />
						<span class="sr-only">{m.spawn_auto_archive()}</span>
					</span>
				{/if}
				{sf.spawnLabel}
			</SplitButton>
		{:else}
			<Button
				data-journey="submit"
				variant="primary"
				style={PRIMARY_END}
				loading={sf.busy}
				disabled={sf.busy || !sf.valid}
				title={sf.disabledReason}
				aria-keyshortcuts={CHORD}
				onclick={sf.submit}
			>
				{sf.spawnLabel}
			</Button>
		{/if}
	</div>
</div>

<style>
	.spawn-foot {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		flex: 1 1 100%;
		min-width: 0;
	}
	.spawn-failure-detail {
		margin: var(--sp-1) 0 0;
		max-height: 8rem;
		overflow-y: auto;
		overflow-x: hidden;
		white-space: pre-wrap;
		font-family: var(--font-mono);
		font-size: var(--text-xs);
	}
	.foot-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-2);
	}
	.foot-quiet {
		display: flex;
		align-items: center;
		gap: var(--sp-1);
		flex: none;
	}
	/* The Launch row has no width to spare at 360px, so the reminder takes
	   its own line rather than truncating the model it exists to show. */
	.foot-reminder {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-2);
		min-width: 0;
	}
	.reminder {
		flex: 0 1 auto;
		min-width: 0;
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		min-height: 36px;
		padding: 0 var(--sp-1);
		border: 0;
		border-radius: var(--r-md);
		background: none;
		color: var(--text-muted);
		font: inherit;
		font-size: var(--fs-sm);
		cursor: pointer;
	}
	.reminder:hover {
		background: var(--bg-elevated-2);
	}
	.reminder-model {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
	.archive-mark {
		display: inline-flex;
		margin-inline-end: var(--sp-1);
	}
</style>
