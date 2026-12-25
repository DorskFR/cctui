<script lang="ts">
	import { Callout, CodeBlock, Heading, Link, Prose, Text } from '@dorsk/tsumikit';
	import type { Doc } from '#lib/docs.server.ts';
	import Architecture from './Architecture.svelte';
	import Shot from './Shot.svelte';

	let { doc, next }: { doc: Doc; next?: { href: string; title: string } } = $props();

	const contents = $derived(doc.blocks.filter((b) => b.kind === 'heading' && b.level === 2));
</script>

<svelte:head>
	<title>{doc.slug === 'index' ? 'cctui' : `${doc.title} · cctui`}</title>
	<meta name="description" content={doc.description} />
</svelte:head>

<div class="page">
	<article>
		<header>
			<Heading level={1}>{doc.title}</Heading>
			<Text as="p" tone="muted">{doc.description}</Text>
		</header>
		{#each doc.blocks as block, i (i)}
			{#if block.kind === 'heading'}
				<div class="h{block.level}">
					<Heading level={block.level} id={block.id}>{block.text}</Heading>
				</div>
			{:else if block.kind === 'text'}
				<Prose html={block.html} class="prose-text" />
			{:else if block.kind === 'code'}
				<CodeBlock code={block.code} lang={block.lang} html={block.html} />
			{:else if block.kind === 'note'}
				<Callout tone={block.tone} role="note"><Prose html={block.html} /></Callout>
			{:else if block.name === 'architecture'}
				<Architecture alt={block.alt} />
			{:else}
				<Shot name={block.name} alt={block.alt} />
			{/if}
		{/each}
		<footer>
			{#if next}<Link href={next.href}>Next: {next.title}</Link>{/if}
			<Link href="https://github.com/DorskFR/cctui/blob/main/site/content/{doc.slug}.md" tone="muted">
				Source of this page
			</Link>
		</footer>
	</article>
	{#if contents.length > 1}
		<nav class="contents" aria-label="On this page">
			<Text as="p" size="xs" tone="muted">On this page</Text>
			{#each contents as heading (heading.kind === 'heading' && heading.id)}
				{#if heading.kind === 'heading'}
					<Link href="#{heading.id}" tone="muted">{heading.text}</Link>
				{/if}
			{/each}
		</nav>
	{/if}
</div>

<style>
	.page {
		--fs-sm: var(--fs-base);
		display: flex;
		justify-content: center;
		gap: var(--sp-8);
		padding: var(--sp-6) var(--sp-4) var(--sp-12);
	}
	article {
		display: flex;
		flex-direction: column;
		gap: var(--sp-4);
		width: 100%;
		max-width: 46rem;
		min-width: 0;
	}
	header {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
	}
	.h2 {
		margin-top: var(--sp-6);
	}
	.h3 {
		margin-top: var(--sp-3);
	}
	footer {
		display: flex;
		flex-wrap: wrap;
		justify-content: space-between;
		gap: var(--sp-3);
		margin-top: var(--sp-8);
		padding-top: var(--sp-4);
		border-top: var(--edge-width) solid var(--surface-edge);
	}
	.contents {
		position: sticky;
		top: calc(var(--header-h) + var(--sp-6));
		display: none;
		flex: none;
		flex-direction: column;
		gap: var(--sp-2);
		align-self: flex-start;
		width: 13rem;
		font-size: var(--fs-xs);
	}
	@container main (min-width: 64rem) {
		.contents {
			display: flex;
		}
	}
</style>
