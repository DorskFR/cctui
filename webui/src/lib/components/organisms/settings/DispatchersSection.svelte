<script lang="ts">
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import DispatchersPanel from '#lib/components/organisms/DispatchersPanel.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let { active = false }: { active?: boolean } = $props();
</script>

<SettingSection id="dispatchers" icon="⇄" title={m.settings_nav_dispatchers()} description={m.settings_dispatchers_help()} admin>
	<!-- The panel mounts on its own page only, so the search matches this text instead. -->
	<div data-setting-group>
		<div data-setting-row data-setting-search="{m.settings_nav_dispatchers()} {m.settings_dispatchers_help()}">
			{#if active}
				<DispatchersPanel heading={false} />
			{/if}
		</div>
	</div>
</SettingSection>
