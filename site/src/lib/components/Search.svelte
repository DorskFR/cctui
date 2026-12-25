<script lang="ts">
	import { tick } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { Button, Icon, IconButton, Input, Kbd, Modal, Text } from '@dorsk/tsumikit';
	import { search, type Part, type Section } from '#lib/search.ts';

	let open = $state(false);
	let query = $state('');
	let index = $state.raw<Section[]>();
	let failed = $state(false);
	let active = $state(0);
	let input = $state<HTMLInputElement | null>(null);
	let list = $state<HTMLElement>();

	const results = $derived(index ? search(index, query) : []);
	const option = (i: number) => `search-result-${i}`;

	async function show() {
		open = true;
		active = 0;
		await tick();
		input?.focus();
		input?.select();
		if (index) return;
		failed = false;
		try {
			const answer = await fetch(resolve('/search.json'));
			if (!answer.ok) throw new Error(answer.statusText);
			index = await answer.json();
		} catch {
			failed = true;
		}
	}

	async function follow(href: string) {
		open = false;
		// The dialog gives the focus back first; the jump comes after that.
		await tick();
		await goto(href);
	}

	function move(to: number) {
		if (!results.length) return;
		active = (to + results.length) % results.length;
		list?.children[active]?.scrollIntoView({ block: 'nearest' });
	}

	function onkeydown(event: KeyboardEvent) {
		if (event.isComposing) return;
		if (event.key === 'ArrowDown') move(active + 1);
		else if (event.key === 'ArrowUp') move(active - 1);
		else if (event.key === 'Enter' && results[active]) follow(results[active].href);
		// A search field would only empty itself.
		else if (event.key === 'Escape') open = false;
		else return;
		event.preventDefault();
	}

	function onshortcut(event: KeyboardEvent) {
		const target = event.target as HTMLElement;
		const typing = target.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(target.tagName);
		const slash = event.key === '/' && !typing && !event.ctrlKey && !event.metaKey && !event.altKey;
		const k = event.key.toLowerCase() === 'k' && (event.ctrlKey || event.metaKey) && !event.shiftKey;
		if (!slash && !k) return;
		event.preventDefault();
		if (!open) show();
	}

	function onclick(event: MouseEvent, href: string) {
		if (event.button || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
		event.preventDefault();
		follow(href);
	}
</script>

{#snippet marked(parts: Part[])}
	{#each parts as part, i (i)}{#if part.hit}<mark>{part.text}</mark>{:else}{part.text}{/if}{/each}
{/snippet}

<svelte:window onkeydown={onshortcut} />

<div class="wide">
	<Button block aria-haspopup="dialog" aria-keyshortcuts="/ Control+K Meta+K" onclick={show}>
		<span class="box"><Icon name="search" /> Search <span class="key"><Kbd keys="/" size="sm" /></span></span>
	</Button>
</div>
<div class="narrow">
	<IconButton icon="search" label="Search" aria-haspopup="dialog" onclick={show} />
</div>

<Modal bind:open title="Search the documentation" size="lg" sound={false}>
	{#snippet body()}
		<div class="search">
			<Input
				bind:el={input}
				bind:value={query}
				type="search"
				icon="search"
				placeholder="Search"
				aria-label="Search the documentation"
				role="combobox"
				aria-expanded={results.length > 0}
				aria-controls="search-results"
				aria-activedescendant={results.length ? option(active) : undefined}
				autocomplete="off"
				spellcheck="false"
				enterkeyhint="go"
				oninput={() => {
					active = 0;
					list?.scrollTo(0, 0);
				}}
				{onkeydown}
			/>
			<div class="results" id="search-results" role="listbox" aria-label="Results" bind:this={list}>
				{#each results as result, i (result.href)}
					<a
						id={option(i)}
						href={result.href}
						role="option"
						aria-selected={i === active}
						tabindex="-1"
						onpointermove={() => (active = i)}
						onclick={(event) => onclick(event, result.href)}
					>
						<span class="where">
							{@render marked(result.page)}{#if result.heading.length}<span class="step">›</span>{@render marked(result.heading)}{/if}
						</span>
						<span class="excerpt">
							{@render marked(result.excerpt)}
						</span>
					</a>
				{/each}
			</div>
			<div role="status">
				{#if failed}
					<Text as="p" tone="muted">The search could not be loaded. Close it and try again.</Text>
				{:else if query.trim() && index && !results.length}
					<Text as="p" tone="muted">Nothing found for “{query.trim()}”.</Text>
				{/if}
			</div>
		</div>
	{/snippet}
</Modal>

<style>
	.wide {
		display: none;
		flex: 0 1 18rem;
		container-type: inline-size;
	}
	.box {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		/* The label of a button is only as wide as its content. */
		width: calc(100cqi - 2 * var(--sp-4));
		color: var(--text-muted);
	}
	.key {
		margin-inline-start: auto;
	}
	@media (min-width: 48rem) {
		.wide {
			display: block;
		}
		.narrow {
			display: none;
		}
	}
	/* One height for every number of results, so that the sheet stands still while one types. */
	.search {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
		height: min(32rem, 60dvh);
	}
	.results {
		overflow-y: auto;
		overscroll-behavior: contain;
	}
	a {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		padding: var(--sp-3);
		border-radius: var(--r-md);
		color: var(--text);
		text-decoration: none;
	}
	a[aria-selected='true'] {
		background: var(--accent-wash);
	}
	.where {
		font-weight: var(--fw-semibold);
	}
	.step {
		margin-inline: var(--sp-2);
		color: var(--text-muted);
	}
	.excerpt {
		color: var(--text-muted);
		font-size: var(--fs-sm);
		overflow-wrap: anywhere;
	}
	mark {
		border-radius: var(--r-sm);
		background: var(--accent-tint);
		color: var(--text);
		font-weight: var(--fw-semibold);
	}
</style>
