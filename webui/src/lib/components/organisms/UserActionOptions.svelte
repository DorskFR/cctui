<script lang="ts">
	import type { AnswerUserActionRequest } from '@bindings/AnswerUserActionRequest';
	import type { UserActionOption } from '@bindings/UserActionOption';
	import { Button, Icon, Input, OptionButton, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { untrack } from 'svelte';
	import { answerDraft, keepAnswerDraft } from './conversation/answerDraft';

	let {
		item,
		title,
		options,
		multi = false,
		disabled = false,
		onanswer
	}: {
		/** Whose answer it is: what is written waits under this id. */
		item: string;
		title: string;
		options: UserActionOption[];
		multi?: boolean;
		disabled?: boolean;
		onanswer: (answer: AnswerUserActionRequest) => void;
	} = $props();

	const held = untrack(() => answerDraft(item));
	const kept = untrack(() => (held?.chosen ?? []).filter((at) => at < options.length));
	const fits = untrack(() => multi) || kept.length <= 1;
	let chosen = $state<number[]>(fits ? kept : []);
	// A single choice that did not go out at the tap was made beside own words.
	let writing = $state(!!held?.text || (untrack(() => !multi) && fits && kept.length > 0));
	let text = $state(held?.text ?? '');
	/** Words that were waiting here take no focus, nor open a phone's keyboard. */
	let asked = $state(false);
	const write = () => (writing = asked = true);
	$effect(() => keepAnswerDraft(item, { chosen: [...chosen], text }));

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
		<OptionButton
			block
			row
			align="start"
			style="min-height: var(--touch-target); align-items: center"
			selected={chosen.includes(at)}
			{disabled}
			onclick={() => tap(at)}
		>
			{#if multi || writing}
				<span class="mark" class:round={!multi} class:on={chosen.includes(at)}>{#if chosen.includes(at)}<Icon name="check" />{/if}</span>
			{/if}
			<span class="words">
				<span class="label">
					<Text size="sm" weight="semibold">{o.label}</Text>
					{#if o.recommended}<Text size="xs" tone="muted">{m.user_actions_recommended()}</Text>{/if}
				</span>
				{#if o.description}<Text size="xs" tone="muted">{o.description}</Text>{/if}
			</span>
		</OptionButton>
	{/each}
	{#if writing || multi}
		<div class="own">
			{#if writing}
				<!-- svelte-ignore a11y_autofocus -->
				<Input
					size="sm"
					grow
					autofocus={asked}
					aria-label={m.user_actions_own_answer()}
					placeholder={m.user_actions_own_answer()}
					bind:value={text}
					onenter={send}
				/>
			{:else}
				<Button variant="link" size="sm" onclick={write}>{m.user_actions_something_else()}</Button>
				<span class="gap"></span>
			{/if}
			<Button variant="primary" size="sm" disabled={!ready || disabled} onclick={send}>{m.user_actions_send()}</Button>
		</div>
	{:else}
		<div class="own">
			<Button variant="link" size="sm" onclick={write}>{m.user_actions_something_else()}</Button>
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
	.mark.on {
		border-color: var(--accent);
		color: var(--accent);
	}
	.words {
		display: flex;
		flex-direction: column;
		min-width: 0;
		color: var(--text);
		font-weight: var(--fw-normal);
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
