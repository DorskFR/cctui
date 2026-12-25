<script lang="ts">
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import AccessPanel from '#lib/components/organisms/access/AccessPanel.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let { active = false }: { active?: boolean } = $props();
</script>

<SettingSection id="users" icon="◎" title={m.settings_sec_users()} description={m.settings_users_help()} admin>
	<!-- The panel mounts on its own page only, so the search matches this text instead. -->
	<div data-setting-group>
		<div data-setting-row data-setting-search="{m.settings_nav_users()} {m.settings_users_help()}">
			{#if active}
				<AccessPanel />
			{/if}
		</div>
	</div>
</SettingSection>
