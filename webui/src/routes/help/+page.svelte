<script lang="ts">
	import PageHead from '#lib/components/molecules/PageHead.svelte';
	import HelpGuides from './HelpGuides.svelte';
	import { m } from '#lib/paraglide/messages.js';
</script>

<div class="page" data-journey="page" data-journey-key="help">
	<PageHead title={m.settings_help_title()} info={m.settings_guides_description()} />
	<HelpGuides />
</div>

<style>
	.page {
		max-width: 47.5rem;
		min-width: 0;
	}
</style>
