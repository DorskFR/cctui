<script lang="ts">
	// Over every page, at the same place, for as long as a voice reads something.
	import { Button } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		raised,
		onstop
	}: {
		/** The user's own words stand below it. */
		raised: boolean;
		onstop: () => void;
	} = $props();
</script>

<div class="stop" class:raised data-journey="voice-stop">
	<Button glyph="stop" pill style="min-height: 44px; pointer-events: auto; box-shadow: var(--shadow-lg)" onclick={onstop}>
		{m.voice_live_interrupt()}
	</Button>
</div>

<style>
	.stop {
		position: fixed;
		inset: auto var(--sp-3) calc(max(var(--bottom-chrome), var(--composer-row-clear, 0px)) + var(--sp-2));
		z-index: calc(var(--z-drawer) + 2);
		display: flex;
		justify-content: center;
		pointer-events: none;
	}
	.raised {
		margin-bottom: calc(var(--sp-8) + var(--sp-8));
	}
</style>
