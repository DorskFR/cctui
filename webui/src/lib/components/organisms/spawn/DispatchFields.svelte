<script lang="ts">
	import type { Snippet } from 'svelte';
	// The "Dispatch (k8s)" branch of the spawn form:
	// dispatcher + adapter selection and the fields forwarded to the dispatcher as
	// `payload` (name, identity, repo, ticket, prompt, prompt file, model, timeout,
	// effort). The adapter picker chooses the claude or codex worker; the
	// model/effort sets follow it.
	import { harnessModelsFallback } from '#lib/domainTables.ts';
	import EffortSlider from './EffortSlider.svelte';
	import ModelPicker from '#lib/components/molecules/ModelPicker.svelte';
	import { Button, Field, Input, Kbd, Select, Text, Textarea } from '@dorsk/tsumikit';
	import { useHarnessModels, useSessions } from '#lib/queries/index.ts';
	import SessionMention from '#lib/components/molecules/SessionMention.svelte';
	import {
		accountAdapters,
		providerForAdapter,
		isCompatibleProvider,
		withAliasTargets,
		declaredModelOptions,
		withDeclaredModels,
		allAdapters,
		adapterLabel,
		type Adapter
	} from './options';
	import type { OAuthAccount } from '#lib/queries/index.ts';
	import type { Form } from './types';
	import InlineCode, { SLOT } from '#lib/components/atoms/InlineCode.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { promptHistory } from '#lib/drafts.ts';
	import { HistoryNav } from '#lib/historyNav.ts';
	import PromptHistoryMenu from '#lib/components/molecules/PromptHistoryMenu.svelte';

	let {
		form = $bindable(),
		dispatcherIds,
		accounts,
		onsubmit,
		promptTools,
		promptToolsWide = false
	}: {
		form: Form;
		dispatcherIds: string[];
		// The caller's accounts. Filtered per selected adapter below.
		accounts: OAuthAccount[];
		// Submit the spawn form from the prompt textarea (Ctrl/⌘+Enter).
		onsubmit?: () => void;
		promptTools?: Snippet;
		promptToolsWide?: boolean;
	} = $props();

	// `#` session-mention popover on the prompt (see SessionMention).
	const sessionsQuery = useSessions(() => false);
	const mentionSessions = $derived(sessionsQuery.data?.sessions ?? []);
	let promptEl = $state<HTMLTextAreaElement | null>(null);

	const nav = new HistoryNav({
		list: () => promptHistory.get(),
		value: () => form.prompt,
		setValue: (v) => (form.prompt = v),
		el: () => promptEl
	});

	const adapter = $derived(form.dispatch_adapter || 'claude-code');
	const isCodex = $derived(adapter === 'codex');

	// Only accounts whose provider family backs the selected harness apply
	// (provider-family union): a claude worker needs an anthropic-family
	// provider, a codex worker an openai-family one.
	const dispatchAccounts = $derived(accounts.filter((a) => accountAdapters(a).includes(adapter)));
	const selectedAccount = $derived(
		form.account ? dispatchAccounts.find((a) => a.name === form.account) : undefined
	);
	const selectedProvider = $derived(providerForAdapter(selectedAccount, adapter));
	const accountModelOptions = $derived(declaredModelOptions(selectedProvider?.models));
	const usesAccountModels = $derived(!!selectedProvider && isCompatibleProvider(selectedProvider.provider));
	// Native families for the selected harness. An ephemeral worker has no
	// machine-scoped catalog, so codex dispatch reads the cross-machine merge
	// (static offline list when empty); claude families are annotated with the
	// account's alias targets.
	const harness = $derived(adapter);
	const harnessModels = useHarnessModels(
		() => harness,
		() => '',
		() => (isCodex ? form.model_codex : '')
	);
	const nativeModels = $derived(
		harnessModels.data?.models ?? harnessModelsFallback(harness).models
	);
	const nativeModelOptions = $derived(
		withDeclaredModels(
			selectedProvider?.models,
			isCodex ? nativeModels : withAliasTargets(nativeModels, selectedProvider?.model_aliases)
		)
	);
	const nativeEfforts = $derived(
		harnessModels.data?.efforts ?? harnessModelsFallback(harness).efforts
	);

	$effect(() => {
		if (form.account && !dispatchAccounts.some((a) => a.name === form.account)) {
			form.account = '';
		}
	});
	// Keep account_provider tracking the credential actually in use.
	$effect(() => {
		form.account_provider = selectedProvider?.provider ?? '';
	});

	// The advanced pack knobs start folded: the URL alone covers the common case
	// (it carries @ref/#subdir), but stay open when a draft/prefill set one.
	let packAdvanced = $state(
		!!(form.context_pack_ref || form.context_pack_subdir || form.context_pack_token)
	);
</script>

{#if dispatcherIds.length >= 1}
	<Field label={m.dispatch_dispatcher_label()} for="sp-dispatcher">
		<Select id="sp-dispatcher" bind:value={form.dispatcher}>
			{#each dispatcherIds as d (d)}<option value={d}>{d}</option>{/each}
		</Select>
	</Field>
{/if}

<Field label={m.spawn_field_harness()} for="sp-adapter-d">
	<Select id="sp-adapter-d" bind:value={form.dispatch_adapter}>
		{#each allAdapters as a (a)}<option value={a}>{adapterLabel(a)}</option>{/each}
	</Select>
	<Text tone="faint" size="xs">
		{isCodex ? m.dispatch_harness_codex_hint() : m.dispatch_harness_claude_hint()}
	</Text>
</Field>

<Field label={m.dispatch_name_label()} for="sp-name-d">
	<Input id="sp-name-d" placeholder={m.spawn_session_label_placeholder()} bind:value={form.name} />
	<Text tone="faint" size="xs"><InlineCode text={m.dispatch_name_hint({ flag: SLOT })} code="--name" /></Text>
</Field>

<Field label={m.dispatch_identity_label()} for="sp-identity">
	<Input id="sp-identity" mono placeholder="alice" bind:value={form.identity} />
	<Text tone="faint" size="xs">{m.dispatch_identity_hint()}</Text>
</Field>

<Field label={m.dispatch_repo_label()} for="sp-repo">
	<Input id="sp-repo" mono placeholder="cctui" bind:value={form.repo} />
	<Text tone="faint" size="xs">{m.dispatch_repo_hint()}</Text>
</Field>

<Field label={m.dispatch_ticket_label()} for="sp-ticket">
	<Input id="sp-ticket" mono placeholder="PROJ-1234" bind:value={form.ticket} />
	<Text tone="faint" size="xs">{m.dispatch_ticket_hint()}</Text>
</Field>

<Field for="sp-prompt-d">
	{#snippet hint()}
		<span class="chord-hint"><Kbd keys="mod+enter" /> {m.spawn_submit_hint_dispatch()}</span>
	{/snippet}
	<div class="prompt-head">
		<PromptHistoryMenu
			onpick={(v) => {
				nav.recall(v);
				promptEl?.focus();
			}}
		/>
		<label class="prompt-label" for="sp-prompt-d">{m.dispatch_prompt_label()}</label>
		{#if promptTools}<span class="prompt-tools" class:wide={promptToolsWide}>{@render promptTools()}</span>{/if}
	</div>
	<SessionMention bind:value={form.prompt} el={promptEl} sessions={mentionSessions}>
		<Textarea
			id="sp-prompt-d"
			style="min-height:8rem;max-height:60vh;resize:none;overflow-y:auto"
			placeholder={m.dispatch_prompt_placeholder()}
			bind:value={form.prompt}
			bind:el={promptEl}
			autoresize
			submitOn="mod-enter"
			onsubmit={() => onsubmit?.()}
			onkeydown={(e: KeyboardEvent) => {
				nav.handleKey(e);
			}}
		/>
	</SessionMention>
</Field>

<Field label={m.dispatch_prompt_file_label()} for="sp-prompt-file">
	<Input id="sp-prompt-file" mono placeholder="implement-from-ticket.md" bind:value={form.prompt_file} />
	<Text tone="faint" size="xs">{m.dispatch_prompt_file_hint()}</Text>
</Field>

{#if dispatchAccounts.length}
	<Field label={m.dispatch_account_label()} for="sp-account-d">
		<Select id="sp-account-d" bind:value={form.account}>
			<option value="">{m.dispatch_account_default()}</option>
			{#each dispatchAccounts as a (a.id)}
				<option value={a.name}>{a.name} ({providerForAdapter(a, adapter)?.provider})</option>
			{/each}
		</Select>
		<Text tone="faint" size="xs">{m.dispatch_account_hint()}</Text>
	</Field>
{/if}

<div class="row gap">
	<div class="grow">
		<Field label={m.spawn_field_model()} for="sp-model">
			{#if usesAccountModels}
				<ModelPicker
					id="sp-model"
					bind:value={form.model_account}
					options={accountModelOptions.length
						? accountModelOptions
						: [{ v: '', label: m.spawn_model_default(), disabled: false }]}
				/>
			{:else if isCodex}
				<ModelPicker id="sp-model" bind:value={form.model_codex} options={nativeModelOptions} />
			{:else}
				<ModelPicker id="sp-model" bind:value={form.model_claude} options={nativeModelOptions} />
			{/if}
		</Field>
	</div>
	<div class="grow">
		<Field label={m.dispatch_timeout_label()} for="sp-timeout">
			<Input id="sp-timeout" inputmode="numeric" style="font-variant-numeric: tabular-nums" placeholder={m.dispatch_timeout_placeholder()} bind:value={form.timeout} />
		</Field>
	</div>
</div>

<div class="pack">
	<Text as="div" size="sm" weight="semibold">{m.dispatch_pack_section()}</Text>

	<Field label={m.dispatch_pack_url_label()} for="sp-pack-url">
		<Input
			id="sp-pack-url"
			mono
			placeholder="https://github.com/org/pack@main#subdir"
			bind:value={form.context_pack_url}
		/>
		<Text tone="faint" size="xs">{m.dispatch_pack_url_hint()}</Text>
	</Field>

	<Button
		variant="ghost"
		size="sm"
		style="align-self:flex-start"
		aria-expanded={packAdvanced}
		onclick={() => (packAdvanced = !packAdvanced)}
	>
		{m.dispatch_pack_advanced()}
	</Button>

	{#if packAdvanced}
		<Field label={m.dispatch_pack_ref_label()} for="sp-pack-ref">
			<Input id="sp-pack-ref" mono placeholder="main" bind:value={form.context_pack_ref} />
			<Text tone="faint" size="xs">{m.dispatch_pack_ref_hint()}</Text>
		</Field>

		<Field label={m.dispatch_pack_subdir_label()} for="sp-pack-subdir">
			<Input id="sp-pack-subdir" mono placeholder="packs/cctui" bind:value={form.context_pack_subdir} />
			<Text tone="faint" size="xs">{m.dispatch_pack_subdir_hint()}</Text>
		</Field>

		<Field label={m.dispatch_pack_token_label()} for="sp-pack-token">
			<Input
				id="sp-pack-token"
				mono
				type="password"
				placeholder="ghp_… / vault:… / k8s:…"
				bind:value={form.context_pack_token}
			/>
			<Text tone="faint" size="xs">{m.dispatch_pack_token_hint()}</Text>
		</Field>
	{/if}
</div>

{#if isCodex}
	<EffortSlider
		id="sp-effort-d"
		levels={nativeEfforts}
		current={form.effort_codex}
		onset={(v) => (form.effort_codex = v)}
	/>
{:else}
	<EffortSlider
		id="sp-effort-d"
		levels={nativeEfforts}
		current={form.effort_claude}
		onset={(v) => (form.effort_claude = v)}
	/>
{/if}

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
	.row.gap {
		display: flex;
		gap: var(--sp-2);
	}
	.grow {
		flex: 1;
		min-width: 0;
	}
	.pack {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		padding: var(--sp-2);
		border: 1px solid var(--border);
		border-radius: var(--r-md);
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
