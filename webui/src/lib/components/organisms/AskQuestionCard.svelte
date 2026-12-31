<script lang="ts">
	import { renderMarkdown } from '#lib/markdown.ts';
	import { Badge, Button, Heading, Input, Kbd, OptionButton, RadioGroup, Text } from '@dorsk/tsumikit';
	import type { RadioOption } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import { submitChord } from '#lib/platform.ts';
	import { formatAnswerText, type AskOutcome } from './conversation/askAnswer';
	import { answerGuard } from './conversation/answerGuard';
	import { askDraft, askSignature, keepAskDraft } from './conversation/askDraft';

	interface Opt {
		label: string;
		description?: string;
		preview?: string;
	}
	interface Question {
		header?: string;
		question: string;
		multiSelect?: boolean;
		options: Opt[];
	}

	let {
		questions,
		interactive,
		outcome,
		scope,
		onsubmit
	}: {
		questions: Question[];
		interactive: boolean;
		/** Set once the transcript shows what became of the question: the card
		 * renders as a compact record instead of the form. */
		outcome?: AskOutcome;
		/** Whose question it is; with it, an unsent answer survives a remount. */
		scope?: string;
		/** `picks` is the structured per-question option selection (0-based
		 * indices) when every answer is a pure option pick, or `null` when any
		 * question used the free-text "Other…" field — the daemon answers the
		 * real form natively from picks and only falls back to
		 * dismiss-then-reply for free text. */
		onsubmit: (text: string, picks: number[][] | null) => void;
	} = $props();

	// Per-question chosen option indices + free-text "Other". Seeded from
	// `questions` and RE-seeded whenever the prop's shape changes:
	// the live card instance is reused across successive asks, so without this the
	// arrays kept the previous ask's length/values — indexing into a stale slot
	// left `answeredAll` wrong and the answer un-submittable ("stuck pending").
	// svelte-ignore state_referenced_locally
	const held = scope ? askDraft(scope, questions) : null;
	// svelte-ignore state_referenced_locally
	let chosen = $state<Set<number>[]>(questions.map((_, i) => new Set(held?.chosen[i])));
	// svelte-ignore state_referenced_locally
	let other = $state<string[]>(questions.map((_, i) => held?.other[i] ?? ''));
	// Which option's preview is shown per question (last hovered/selected).
	// svelte-ignore state_referenced_locally
	let focused = $state<number[]>(questions.map(() => 0));
	// Re-seed on a question-set change. Keyed on a cheap signature (count + the
	// joined question texts) so an identity-churn from a re-render that carries the
	// SAME questions doesn't wipe an in-progress selection.
	// svelte-ignore state_referenced_locally
	let lastSig = askSignature(questions);
	$effect(() => {
		const sig = askSignature(questions);
		if (sig === lastSig) return;
		lastSig = sig;
		chosen = questions.map(() => new Set<number>());
		other = questions.map(() => '');
		focused = questions.map(() => 0);
	});
	// Optimistic local lock: the card is fully prop-driven, so without
	// this it stays editable/"Send answer" until the server round-trip flips
	// `interactive` to false — a multi-second lag. Setting `submitted` on click
	// flips the card to its in-flight state instantly, independent of the server.
	let submitted = $state(false);
	// Editable only while interactive AND not yet submitted.
	const live = $derived(interactive && !submitted);
	$effect(() => {
		if (!scope || !live) return;
		keepAskDraft(scope, questions, { chosen: chosen.map((c) => [...c]), other: [...other] });
	});
	// Release the optimistic lock if the parent re-enables the card:
	// `interactive` goes false while an answer is in flight and flips back to
	// true only if that answer failed to deliver (the parent clears its
	// `answering` lock). Detecting the false→true edge lets a failed answer be
	// resubmitted instead of staying stuck on "Answering…".
	// svelte-ignore state_referenced_locally
	let wasInteractive = interactive;
	$effect(() => {
		if (interactive && !wasInteractive) submitted = false;
		wasInteractive = interactive;
	});

	function pick(qi: number, oi: number) {
		if (!live) return;
		const q = questions[qi];
		const set = new Set(chosen[qi]);
		if (q.multiSelect) {
			if (set.has(oi)) set.delete(oi);
			else set.add(oi);
		} else {
			set.clear();
			set.add(oi);
		}
		chosen[qi] = set;
		focused[qi] = oi;
	}

	const radioOptions = (q: Question): RadioOption[] =>
		q.options.map((o, oi) => ({
			value: String(oi),
			label: o.label,
			description: o.description,
			disabled: !live
		}));

	const singleValue = (qi: number) => {
		const [first] = [...chosen[qi]];
		return first === undefined ? undefined : String(first);
	};

	function pickValue(qi: number, v: string | undefined) {
		if (v === undefined) return;
		pick(qi, Number(v));
	}

	const answeredAll = $derived(
		questions.every((_, qi) => chosen[qi].size > 0 || other[qi].trim().length > 0)
	);

	function buildAnswer(): string {
		const answers = questions.map((q, qi) => {
			const picks = [...chosen[qi]].map((oi) => q.options[oi]?.label).filter((l): l is string => !!l);
			if (other[qi].trim()) picks.push(other[qi].trim());
			return picks;
		});
		return formatAnswerText(questions, answers);
	}

	const isOption = (q: Question, a: string) => q.options.some((o) => o.label === a);

	/** Structured selection for the native answer path: one sorted
	 * list of 0-based option indices per question, or `null` if any question
	 * was answered (even partially) via the free-text "Other…" field. */
	function buildPicks(): number[][] | null {
		if (other.some((t) => t.trim().length > 0)) return null;
		return questions.map((_, qi) => [...chosen[qi]].sort((a, b) => a - b));
	}

	function submit(): boolean {
		if (!live || !answeredAll) return false;
		submitted = true; // optimistic flip — show "Answering…" immediately
		if (scope) keepAskDraft(scope, questions, null);
		onsubmit(buildAnswer(), buildPicks());
		return true;
	}
</script>

{#if outcome}
	<div class="ask record" data-testid="ask-record" data-outcome={outcome.kind}>
		<Text size="xs" tone="muted" weight="medium">
			{#if outcome.kind === 'answered'}
				{questions.length > 1 ? m.l5_ask_answered_many() : m.l5_ask_answered_one()}
			{:else if outcome.kind === 'skipped'}
				{m.l5_ask_skipped()}
			{:else}
				{m.l5_ask_no_answer()}
			{/if}
		</Text>
		{#each questions as q, qi (qi)}
			{@const answers = outcome.kind === 'answered' ? (outcome.answers[qi] ?? []) : []}
			<div class="q">
				<div class="q-top">
					{#if q.header}<Badge>{q.header}</Badge>{/if}
					<Text size="sm" tone="muted">{q.question}</Text>
				</div>
				{#if answers.length}
					<ul class="answers">
						{#each answers as a, ai (ai)}
							<li class:free={!isOption(q, a)} data-testid="ask-answer">
								{#if isOption(q, a)}<span class="tick" aria-hidden="true">✓</span>{/if}<Text
									as="span"
									size="sm"
									weight="medium"
									italic={!isOption(q, a)}>{isOption(q, a) ? a : `“${a}”`}</Text
								>
							</li>
						{/each}
					</ul>
				{:else if outcome.kind === 'answered'}
					<Text size="xs" tone="faint" italic>{m.l5_ask_no_answer_for_question()}</Text>
				{/if}
			</div>
		{/each}
	</div>
{:else}
<div class="ask" class:done={!live} use:submitChord={submit} use:answerGuard>
	<Heading level={3} size="sm">{questions.length > 1 ? m.ask_questions_heading() : m.ask_question_heading()}</Heading>
	{#each questions as q, qi (qi)}
		{@const hasPreview = q.options.some((o) => o.preview)}
		<div class="q">
			<div class="q-top">
				{#if q.header}<Badge>{q.header}</Badge>{/if}
				<Text weight="medium">{q.question}</Text>
				{#if q.multiSelect}<Text tone="muted" size="xs">{m.ask_choose_any()}</Text>{/if}
			</div>
			<div class="q-body" class:split={hasPreview}>
				<div class="opts accent-scope">
					{#if q.multiSelect}
						{#each q.options as o, oi (oi)}
							<OptionButton
								block
								align="start"
								value={String(oi)}
								description={o.description}
								selected={chosen[qi].has(oi)}
								disabled={!live}
								onclick={() => pick(qi, oi)}
								onfocuschange={(v) => (focused[qi] = Number(v))}
							>
								{o.label}
							</OptionButton>
						{/each}
					{:else}
						<RadioGroup
							variant="rows"
							label={q.question}
							options={radioOptions(q)}
							bind:value={() => singleValue(qi), (v) => pickValue(qi, v)}
							onfocuschange={(v) => (focused[qi] = Number(v))}
						/>
					{/if}
					<div class="other">
						<span class="mark">✎</span>
						<Input
							size="sm"
							grow
							aria-label={m.ask_other_placeholder()}
							placeholder={m.ask_other_placeholder()}
							bind:value={other[qi]}
							disabled={!live}
						/>
					</div>
				</div>
				{#if hasPreview}
					<div class="preview">
						{#if q.options[focused[qi]]?.preview}
							<div class="preview-body">{@html renderMarkdown(q.options[focused[qi]].preview ?? '')}</div>
						{:else}
							<Text as="div" tone="muted" size="xs">{m.ask_no_preview()}</Text>
						{/if}
					</div>
				{/if}
			</div>
		</div>
	{/each}
	{#if live}
		<div class="send">
			<Button
				variant="primary"
				shrink={false}
				disabled={!answeredAll}
				aria-keyshortcuts="Control+Enter Meta+Enter"
				data-answers="send"
				onclick={submit}>{m.ask_send_answer()}</Button
			>
			<Kbd keys="mod+enter" />
		</div>
	{:else if submitted && interactive}
		<Text as="div" tone="muted" size="xs" italic>{m.ask_answering()}</Text>
	{:else}
		<Text as="div" tone="muted" size="xs" italic>{m.ask_answered()}</Text>
	{/if}
</div>
{/if}

<style>
	.ask {
		border: 1px solid var(--c-violet);
		border-radius: var(--r-md);
		background: color-mix(in srgb, var(--c-violet) 6%, var(--bg-elevated));
		padding: var(--sp-3);
		margin: var(--sp-2) 0;
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	.ask.done {
		opacity: 0.7;
		border-color: var(--border);
		background: var(--bg-elevated-2);
	}
	.ask.record {
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
		border-color: color-mix(in srgb, var(--c-violet) 45%, var(--border));
		background: var(--bg-elevated);
	}
	.answers {
		list-style: none;
		margin: 0;
		padding: 0;
		display: flex;
		flex-wrap: wrap;
		gap: var(--sp-1);
	}
	.answers li {
		display: inline-flex;
		align-items: baseline;
		gap: var(--sp-1);
		padding: 2px var(--sp-2);
		border-radius: var(--r-sm);
		background: color-mix(in srgb, var(--c-violet) 16%, transparent);
	}
	.answers li.free {
		background: var(--bg-elevated-2);
	}
	.tick {
		color: var(--c-violet);
		font-size: var(--fs-xs);
	}
	.q {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
	.q-top {
		display: flex;
		align-items: baseline;
		flex-wrap: wrap;
		gap: var(--sp-2);
	}
	.q-body.split {
		display: grid;
		grid-template-columns: 1fr 1fr;
		gap: var(--sp-3);
		align-items: start;
	}
	.opts {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		--accent: var(--c-violet);
	}
	.send {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
	}
	.mark {
		flex: 0 0 auto;
		font-size: var(--fs-sm);
	}
	.other {
		display: flex;
		gap: var(--sp-2);
		align-items: center;
		padding: 0 var(--sp-2);
	}
	.preview {
		border: 1px solid var(--border);
		border-radius: var(--r-sm);
		background: var(--bg);
		padding: var(--sp-2);
		max-height: 320px;
		overflow-y: auto;
		overflow-x: hidden;
		font-family: var(--font-mono, monospace);
		font-size: var(--fs-xs);
	}
</style>
