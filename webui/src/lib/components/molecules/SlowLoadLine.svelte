<script lang="ts">
	import { navigating } from '$app/state';
	import { m } from '#lib/paraglide/messages.js';

	const SHOW_AFTER_MS = 300;
	const going = $derived(navigating.to !== null);
	let slow = $state(false);
	$effect(() => {
		if (!going) return;
		const timer = setTimeout(() => (slow = true), SHOW_AFTER_MS);
		return () => {
			clearTimeout(timer);
			slow = false;
		};
	});
</script>

{#if slow}
	<div class="line" role="progressbar" aria-label={m.common_loading()} data-testid="slow-load"></div>
{/if}

<style>
	.line {
		position: fixed;
		z-index: var(--z-toast);
		top: var(--safe-top);
		left: 0;
		right: 0;
		height: 2px;
		overflow: hidden;
		pointer-events: none;
	}
	.line::after {
		content: '';
		position: absolute;
		inset: 0;
		width: 40%;
		background: var(--accent);
		animation: run 1.1s ease-in-out infinite;
	}
	@keyframes run {
		from {
			transform: translateX(-100%);
		}
		to {
			transform: translateX(250%);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.line::after {
			width: 100%;
			animation: none;
		}
	}
</style>
