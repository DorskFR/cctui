<script lang="ts">
	import { untrack } from 'svelte';
	import { Switch, Text, Textarea } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';
	import {
		AUTO_LISTS,
		classifiesAllShell,
		parseRules,
		readList,
		setClassifyAllShell,
		writeList,
		type AutoList
	} from './auto-mode.logic';

	let {
		settings = $bindable({}),
		intro = m.auto_mode_intro()
	}: { settings?: Record<string, unknown>; intro?: string } = $props();

	const TITLE: Record<AutoList, () => string> = {
		environment: m.auto_mode_environment,
		allow: m.auto_mode_allow,
		soft_deny: m.auto_mode_soft_deny,
		hard_deny: m.auto_mode_hard_deny
	};
	const HELP: Record<AutoList, () => string> = {
		environment: m.auto_mode_environment_help,
		allow: m.auto_mode_allow_help,
		soft_deny: m.auto_mode_soft_deny_help,
		hard_deny: m.auto_mode_hard_deny_help
	};

	const textOf = (list: AutoList) => readList(settings, list).rules.join('\n');
	const texts = () =>
		Object.fromEntries(AUTO_LISTS.map((l) => [l, textOf(l)])) as Record<AutoList, string>;
	let drafts = $state(untrack(texts));

	// A discard or a save replaces the settings; typing must keep its blank lines.
	$effect(() => {
		const now = texts();
		untrack(() => {
			for (const l of AUTO_LISTS)
				if (parseRules(drafts[l]).join('\n') !== now[l]) drafts[l] = now[l];
		});
	});

	function type(list: AutoList, text: string) {
		drafts[list] = text;
		settings = writeList(settings, list, {
			rules: parseRules(text),
			defaults: readList(settings, list).defaults
		});
	}
	const keep = (list: AutoList, defaults: boolean) =>
		(settings = writeList(settings, list, { rules: readList(settings, list).rules, defaults }));
</script>

<div class="page" data-auto-mode>
	<Text as="p" tone="muted" size="sm" measure="60ch">{intro}</Text>
	{#each AUTO_LISTS as list (list)}
		{@const now = readList(settings, list)}
		<div class="list" data-auto-list={list}>
			<div class="head">
				<Text as="span" size="sm" weight="medium">{TITLE[list]()}</Text>
				<Switch
					size="sm"
					labelVisible
					label={m.auto_mode_keep_defaults()}
					bind:checked={() => now.defaults, (on: boolean) => keep(list, on)}
				/>
			</div>
			<Text as="div" size="xs" tone="faint">{HELP[list]()}</Text>
			<Textarea
				rows={2}
				autoresize
				maxHeight="40vh"
				aria-label={TITLE[list]()}
				placeholder={m.auto_mode_placeholder()}
				value={drafts[list]}
				oninput={(e) => type(list, (e.currentTarget as HTMLTextAreaElement).value)}
			/>
			{#if !now.defaults}
				<Text as="div" size="xs" tone="warn" data-auto-replaced>
					{now.rules.length ? m.auto_mode_replaced() : m.auto_mode_replaced_empty()}
				</Text>
			{/if}
		</div>
	{/each}
	<Switch
		size="sm"
		labelVisible
		label={m.auto_mode_all_shell()}
		bind:checked={() => classifiesAllShell(settings), (on: boolean) => (settings = setClassifyAllShell(settings, on))}
	/>
</div>

<style>
	.page,
	.list {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		min-width: 0;
	}
	.page {
		gap: var(--sp-4);
	}
	.head {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-1) var(--sp-3);
	}
</style>
