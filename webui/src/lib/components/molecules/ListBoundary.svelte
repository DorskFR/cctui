<script lang="ts">
	import type { Snippet } from 'svelte';
	import { Button, Callout } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	// Keeps a list that throws from taking the page down. Most such errors come
	// from lists caught between two refreshes, so it first tries again by itself.
	let {
		name,
		children,
		retryMs = 1000
	}: {
		/** Names the list in the console. */
		name: string;
		children: Snippet;
		retryMs?: number;
	} = $props();

	const TRIES = 2;
	let tries = 0;
	let timer: ReturnType<typeof setTimeout> | undefined;
	$effect(() => () => clearTimeout(timer));

	function onerror(error: unknown, reset: () => void) {
		console.error(`${name} crashed`, error);
		if (tries >= TRIES) return;
		tries++;
		timer = setTimeout(reset, retryMs);
	}

	function retry(reset: () => void) {
		clearTimeout(timer);
		tries = 0;
		reset();
	}
</script>

<svelte:boundary {onerror}>
	{@render children()}
	{#snippet failed(_, reset)}
		<div role="alert" data-testid="list-crashed">
			<Callout tone="danger">
				{m.common_error()}
				<Button size="sm" onclick={() => retry(reset)}>{m.common_retry()}</Button>
			</Callout>
		</div>
	{/snippet}
</svelte:boundary>
