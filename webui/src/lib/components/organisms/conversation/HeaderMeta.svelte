<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { compact, usd } from '#lib/format.ts';
	import { tokenUsageLayout, bustReasonKey } from '#lib/components/molecules/TokenUsage.logic.ts';
	import ProviderPill from '#lib/components/molecules/ProviderPill.svelte';
	import AdapterIcon from '#lib/components/atoms/AdapterIcon.svelte';
	import AccountBadge from '#lib/components/molecules/AccountBadge.svelte';
	import RebindTrail from '#lib/components/molecules/RebindTrail.svelte';
	import ContextMeter from './ContextMeter.svelte';
	import { contextMeter } from './contextMeter';
	import { headerCost } from './headerCost';
	import { langfuseCostLabel } from '#lib/spend.ts';
	import { Badge, Divider, Icon, IconButton, Select, Switch, Text } from '@dorsk/tsumikit';
	import { harnessModelsFallback } from '#lib/domainTables.ts';
	import { harnessCapabilities } from '#lib/harnesses.ts';
	import { harnessTable } from '#lib/harnesses.svelte.ts';
	import {
		useCapabilities,
		useHarnessModels,
		useSessionLangfuse
	} from '#lib/queries/index.ts';
	import { useToolGuard, useToolGuardActions } from '#lib/queries/toolGuard.ts';
	import { useSessionHookPolicy } from '#lib/queries/hookPolicy.ts';
	import { describeRule, hookChip } from './hook-policy.logic';
	import { canOfferBypass } from '#lib/tool-guard-bypass.logic.ts';
	import ModelPicker from '#lib/components/molecules/ModelPicker.svelte';
	import CodexModelsRefresh from '#lib/components/molecules/CodexModelsRefresh.svelte';
	import { toasts } from '#lib/toast.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { hasFeature } from '#lib/features.svelte.ts';

	let {
		session,
		archived,
		box = 'md',
		brief = false,
		ringOnly = false,
		onsetmodel,
		onfork
	}: {
		session: SessionListItem;
		archived: boolean;
		box?: 'sm' | 'md';
		/** Logo and context only on the pill; the popover always holds it all. */
		brief?: boolean;
		ringOnly?: boolean;
		onsetmodel: (model: string, effort: string) => void;
		/** Omitted → the model chip is a plain readout, not a fork trigger. */
		onfork?: () => void;
	} = $props();

	const usage = $derived(session.token_usage);
	const totals = $derived(tokenUsageLayout(usage));
	const bust = $derived(usage.cache_bust ?? null);
	const bustReason = $derived.by(() => {
		switch (bustReasonKey(bust?.reason ?? '')) {
			case 'ttl_expired':
				return m.sessions_token_bust_reason_ttl_expired();
			case 'provider_miss':
				return m.sessions_token_bust_reason_provider_miss();
			default:
				return m.sessions_token_bust_reason_unknown();
		}
	});

	let detailsOpen = $state(false);
	const caps = useCapabilities();
	const langfuseAvailable = $derived(hasFeature('observability') && !!caps.data?.langfuse?.available);
	const lf = useSessionLangfuse(
		() => session.id,
		() => langfuseAvailable
	);
	const calls = $derived(lf.data?.partial ? 0 : Number(lf.data?.trace_count ?? 0));
	const cost = $derived(headerCost(totals.cost, totals.total, lf.data));
	const meter = $derived(contextMeter(session));
	const pillContext = $derived(
		meter && {
			fill: meter.fill,
			text: meter.fill === null ? meter.label : `${Math.round(meter.fill * 100)}%`
		}
	);
	const lfLink = $derived.by(() => {
		const c = caps.data?.langfuse;
		return c?.public_host && c.project_id ? `${c.public_host}/project/${c.project_id}/sessions/${session.id}` : null;
	});

	const toolGuard = useToolGuard(
		() => session.id,
		() => detailsOpen
	);
	const toolGuardActions = useToolGuardActions();
	const hookPolicy = useSessionHookPolicy(
		() => session.id,
		() => detailsOpen
	);
	const hooks = $derived(hookChip(hookPolicy.data));
	const toolGuardSwitch = $derived(canOfferBypass(toolGuard.data, archived));
	let toolGuardSaving = $state(false);
	async function setToolGuard(on: boolean) {
		toolGuardSaving = true;
		try {
			await toolGuardActions.set(session.id, !on);
			toasts.ok(on ? m.tool_guard_restored() : m.tool_guard_bypassed());
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			toolGuardSaving = false;
		}
	}

	// In-place model/effort editor, where the harness can switch model.
	const canSetModel = $derived(harnessCapabilities(session.adapter_id, harnessTable()).set_model);
	let modelEditing = $state(false);
	let pendingModel = $state('');
	let pendingEffort = $state('');

	// Fetched only while the editor is open; the server narrows the catalog to
	// the session's machine and the effort list to the pending model.
	const harness = $derived(session.adapter_id ?? 'claude-code');
	const harnessModels = useHarnessModels(
		() => harness,
		() => session.machine_id,
		() => pendingModel,
		() => modelEditing
	);
	const modelOptions = $derived(
		harnessModels.data?.models ?? harnessModelsFallback(harness).models
	);
	const effortOptions = $derived(
		harnessModels.data?.efforts ?? harnessModelsFallback(harness).efforts
	);

	function openModelEditor() {
		pendingModel = session.model ?? '';
		pendingEffort = session.effort ?? '';
		modelEditing = true;
	}
	function applyModelChange() {
		const model = pendingModel.trim();
		const effort = pendingEffort.trim();
		modelEditing = false;
		if (!model && !effort) return;
		onsetmodel(model, effort);
	}
</script>

{#snippet modelText(model: string)}
	<span class="ellipsis">{model}{#if session.effort}<span class="m-effort">{` · ${session.effort}`}</span>{/if}</span>
{/snippet}

{#snippet costText()}
	{#if cost.source === 'plan'}
		<Text size="xs" tone="faint">{m.drawer_cost_plan()}</Text>
	{:else if cost.source === 'langfuse'}
		{@const label = m.drawer_cost_with_source({ cost: langfuseCostLabel(cost.usd), source: m.drawer_cost_source_langfuse() })}
		{#if lfLink}
			<a class="lf-link" href={lfLink} target="_blank" rel="noopener noreferrer"
				><Text numeric nowrap size="xs" tone="muted" weight="semibold">{label}</Text></a
			>
		{:else}
			<Text numeric nowrap size="xs" tone="muted" weight="semibold">{label}</Text>
		{/if}
	{:else if cost.source === 'harness'}
		<Text numeric nowrap size="xs" tone="muted" weight="semibold"
			>{m.drawer_cost_with_source({ cost: usd(cost.usd), source: m.drawer_cost_source_harness() })}</Text
		>
	{/if}
{/snippet}

{#snippet modelMeta()}
	{#if canSetModel && !archived}
		{#if modelEditing}
			<span class="model-edit">
				<Badge class="row" style="gap:var(--sp-1);padding:0.05rem var(--sp-1);flex:1 1 auto;min-width:0;max-width:100%">
					<ModelPicker
						id="drawer-details-model"
						compact
						variant="embedded"
						width="full"
						bind:value={pendingModel}
						options={modelOptions}
						aria-label={m.drawer_model_aria()}
					/>
					{#if harness.startsWith('codex')}
						<span class="keep"><CodexModelsRefresh machineId={session.machine_id} size={14} /></span>
					{/if}
					<Select
						variant="embedded"
						width="auto"
						size="sm"
						chevron={false}
						bind:value={pendingEffort}
						aria-label={m.drawer_effort_aria()}
					>
						{#each effortOptions as e (e)}<option value={e}>{e || m.drawer_default_effort()}</option>{/each}
					</Select>
					<span class="keep">
						<IconButton chip variant="default" icon="check" label={m.common_apply()} onclick={applyModelChange} />
						<IconButton chip variant="default" icon="x" label={m.common_cancel()} onclick={() => (modelEditing = false)} />
					</span>
				</Badge>
			</span>
		{:else}
			<span class="model">
				<Badge
					as="button"
					mono
					title={m.drawer_change_model_title()}
					onclick={openModelEditor}
					style="display:inline-flex;align-items:center;gap:0.25em;min-width:0;max-width:100%"
					>{@render modelText(session.model ?? m.drawer_default_model())}<Icon name="edit" size={12} /></Badge
				>
			</span>
		{/if}
	{:else if (session.model || session.effort) && !onfork}
		<span class="model">
			<Badge mono style="min-width:0;max-width:100%">{@render modelText(session.model ?? '')}</Badge>
		</span>
	{:else if session.model || session.effort}
		<span class="model">
			<Badge
				as="button"
				mono
				title={m.drawer_no_inplace_model_title()}
				onclick={onfork}
				style="display:inline-flex;align-items:center;gap:0.25em;min-width:0;max-width:100%"
				>{@render modelText(session.model ?? '')}<Icon name="fork" size={12} /></Badge
			>
		</span>
	{/if}
{/snippet}

<ProviderPill
	adapter={session.adapter_id}
	model={session.model}
	effort={session.effort}
	context={pillContext}
	{brief}
	{ringOnly}
	{box}
	label={m.drawer_meta_details()}
	bind:open={detailsOpen}
	data-journey="head-details"
>
	<div class="metapop">
		<div class="mp-row mp-model" class:editing={modelEditing && canSetModel && !archived}>
			<span class="mp-key"><Text size="xs" tone="faint">{m.drawer_details_model()}</Text></span>
			<span class="mp-val" data-testid="details-model">
				<span class="mp-brand"
					><AdapterIcon adapter={session.adapter_id} size={14} /><AccountBadge name={session.account_name} /><RebindTrail sessionId={session.id} /></span
				>{@render modelMeta()}
			</span>
		</div>
		<ContextMeter {session} {archived} />
		<Divider decorative spacing="0" />
		<div class="mp-grid">
			{#each [
				{ k: m.drawer_details_in(), v: compact(Number(usage.tokens_in)) },
				{ k: m.drawer_details_out(), v: compact(Number(usage.tokens_out)) },
				{ k: m.drawer_details_cache_read(), v: compact(Number(usage.cache_read_tokens)) },
				{ k: m.drawer_details_cache_write(), v: compact(Number(usage.cache_creation_tokens)) }
			] as row (row.k)}
				<span class="mp-key"><Text size="xs" tone="faint">{row.k}</Text></span>
				<span class="mp-num"><Text numeric size="xs" tone="muted">{row.v}</Text></span>
			{/each}
			<span class="mp-key"><Text size="xs" tone="muted" weight="semibold">{m.drawer_details_total()}</Text></span>
			<span class="mp-num"
				><Text numeric size="xs" weight="semibold"
					>{compact(totals.total)}</Text
				></span
			>
			{#if cost.source !== 'none'}
				<span class="mp-key"><Text size="xs" tone="muted" weight="semibold">{m.drawer_details_cost()}</Text></span>
				<span class="mp-num">{@render costText()}</span>
			{/if}
		</div>
		{#if bust}
			<div class="mp-row">
				<span class="mp-key"><Text size="xs" tone="faint">{m.drawer_details_bust()}</Text></span>
				<span class="mp-val"
					><Text size="xs" tone="danger"
						>{m.sessions_token_bust_hint({
							tokens: compact(Number(bust.lost_tokens)),
							cost: usd(Number(bust.lost_usd)),
							reason: bustReason
						})}</Text
					></span
				>
			</div>
		{/if}
		{#if calls > 0}
			<div class="mp-row">
				<span class="mp-key"><Text size="xs" tone="faint">{m.drawer_details_calls()}</Text></span>
				<span class="mp-num"><Text numeric size="xs" tone="muted">{calls}</Text></span>
			</div>
		{/if}
		{#if hooks.kind !== 'none'}
			<Divider decorative spacing="0" />
			<div class="mp-row" data-testid="hook-policy">
				<span class="mp-key"><Text size="xs" tone="faint">{m.hook_policy_title()}</Text></span>
				<span class="mp-val">
					{#if hooks.kind === 'applied'}
						<Badge size="xs" tone="accent">{m.hook_policy_count({ count: hooks.rules.length })}</Badge>
					{:else}
						<Badge size="xs" tone="warn" title={m.hook_policy_unguarded_help()}
							>{m.hook_policy_unguarded()}</Badge
						>
					{/if}
				</span>
			</div>
			<ul class="mp-hooks">
				{#each hooks.rules as rule, i (i)}
					<li><Text variant="code" size="xs" tone="muted">{describeRule(rule)}</Text></li>
				{/each}
			</ul>
		{/if}
		{#if toolGuardSwitch && toolGuard.data}
			{@const tg = toolGuard.data}
			<Divider decorative spacing="0" />
			<div class="mp-row" data-testid="tool-guard-switch">
				<span class="mp-key"><Text size="xs" tone="faint">{m.tool_guard_label()}</Text></span>
				<span class="mp-val">
					<Switch
						size="sm"
						labelVisible
						label={tg.bypass ? m.tool_guard_off() : m.tool_guard_on()}
						disabled={toolGuardSaving}
						bind:checked={() => !tg.bypass, (on) => void setToolGuard(on)}
					/>
				</span>
			</div>
			{#if tg.bypass && tg.by}
				<Text size="xs" tone="faint">{m.tool_guard_off_by({ name: tg.by })}</Text>
			{/if}
		{/if}
	</div>
</ProviderPill>

<style>
	.ellipsis {
		min-width: 0;
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
	}
	.model {
		display: inline-flex;
		flex: 0 1 auto;
		min-width: 0;
		max-width: 100%;
	}
	.model-edit {
		display: contents;
	}
	.metapop {
		display: flex;
		flex-direction: column;
		align-items: stretch;
		gap: var(--sp-2);
		min-width: 0;
		max-width: 100%;
	}
	.mp-grid {
		display: grid;
		grid-template-columns: 1fr auto;
		gap: 0.15rem var(--sp-3);
		align-items: baseline;
	}
	.mp-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-3);
		min-width: 0;
	}
	.mp-key {
		min-width: 0;
	}
	.mp-model.editing {
		flex-wrap: wrap;
	}
	.mp-model.editing .mp-val {
		flex: 1 1 100%;
	}
	.keep {
		display: inline-flex;
		flex: none;
		gap: var(--sp-1);
	}
	.mp-num {
		justify-self: end;
		white-space: nowrap;
	}
	.mp-val {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1-5);
		min-width: 0;
		text-align: right;
	}
	.mp-brand {
		display: inline-flex;
		flex: none;
		align-items: center;
		gap: var(--sp-1);
	}
	.lf-link {
		display: inline-flex;
		gap: 0.3rem;
		align-items: baseline;
		text-decoration: none;
	}
	.lf-link:hover {
		text-decoration: underline;
	}
	.mp-hooks {
		margin: 0;
		padding: 0;
		list-style: none;
		min-width: 0;
		overflow-wrap: anywhere;
	}
</style>
