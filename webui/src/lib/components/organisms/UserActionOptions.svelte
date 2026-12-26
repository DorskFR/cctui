<script lang="ts">
	import type { AnswerUserActionRequest } from '@bindings/AnswerUserActionRequest';
	import type { UserActionOption } from '@bindings/UserActionOption';
	import { Button, Icon, Input, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		title,
		options,
		multi = false,
		disabled = false,
		onanswer
	}: {
		title: string;
		options: UserActionOption[];
		multi?: boolean;
		disabled?: boolean;
		onanswer: (answer: AnswerUserActionRequest) => void;
	} = $props();

	let chosen = $state<number[]>([]);
	let writing = $state(false);
	let text = $state('');

	const ready = $derived(chosen.length > 0 || text.trim().length > 0);

	function tap(at: number) {
		if (!multi && !writing) return onanswer({ picks: [at] });
		if (!multi) chosen = chosen.includes(at) ? [] : [at];
		else chosen = chosen.includes(at) ? chosen.filter((c) => c !== at) : [...chosen, at].sort();
	}

	function send() {
		if (!ready || disabled) return;
		onanswer({ picks: chosen, text: text.trim() || undefined });
	}
</script>

<div class="opts" role="group" aria-label={title} data-ua-options>
	{#each options as o, at (at)}
		<button
			type="button"
			class="opt"
			class:on={chosen.includes(at)}
			{disabled}
			aria-pressed={multi || writing ? chosen.includes(at) : undefined}
			onclick={() => tap(at)}
		>
			{#if multi || writing}
				<span class="mark" class:round={!multi}>{#if chosen.includes(at)}<Icon name="check" />{/if}</span>
			{/if}
			<span class="words">
				<span class="label">
					<Text size="sm" weight="semibold">{o.label}</Text>
					{#if o.recommended}<Text size="xs" tone="muted">{m.user_actions_recommended()}</Text>{/if}
				</span>
				{#if o.description}<Text size="xs" tone="muted">{o.description}</Text>{/if}
			</span>
		</button>
	{/each}
	{#if writing || multi}
		<div class="own">
			{#if writing}
				<!-- svelte-ignore a11y_autofocus -->
				<Input
					size="sm"
					grow
					autofocus
					aria-label={m.user_actions_own_answer()}
					placeholder={m.user_actions_own_answer()}
					bind:value={text}
					onkeydown={(e: KeyboardEvent) => e.key === 'Enter' && !e.isComposing && send()}
				/>
			{:else}
				<Button variant="link" size="sm" onclick={() => (writing = true)}>{m.user_actions_something_else()}</Button>
				<span class="gap"></span>
			{/if}
			<Button variant="primary" size="sm" disabled={!ready || disabled} onclick={send}>{m.user_actions_send()}</Button>
		</div>
	{:else}
		<div class="own">
			<Button variant="link" size="sm" onclick={() => (writing = true)}>{m.user_actions_something_else()}</Button>
		</div>
	{/if}
</div>

<style>
	.opts {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		padding-block: var(--sp-1);
		max-width: 40rem;
	}
	.opt {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		width: 100%;
		min-height: var(--touch-target);
		padding: var(--sp-1) var(--sp-3);
		border: 1px solid var(--border);
		border-radius: var(--r-sm);
		background: var(--bg-elevated-2);
		color: var(--text);
		font: inherit;
		text-align: start;
		cursor: pointer;
	}
	.opt:hover,
	.opt.on {
		border-color: var(--accent);
	}
	.opt.on {
		background: color-mix(in srgb, var(--accent) 12%, var(--bg-elevated-2));
	}
	.opt:focus-visible {
		outline: 2px solid var(--accent);
		outline-offset: 1px;
	}
	.mark {
		flex: none;
		display: inline-flex;
		align-items: center;
		justify-content: center;
		width: 1.25rem;
		height: 1.25rem;
		border: 1px solid var(--border-strong, var(--text-muted));
		border-radius: var(--r-sm);
		font-size: var(--fs-xs);
	}
	.mark.round {
		border-radius: 50%;
	}
	.on .mark {
		border-color: var(--accent);
		color: var(--accent);
	}
	.words {
		display: flex;
		flex-direction: column;
		min-width: 0;
		overflow-wrap: anywhere;
	}
	.label {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		column-gap: var(--sp-2);
	}
	.own {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-height: var(--touch-target);
	}
	.gap {
		flex: 1;
	}
</style>
