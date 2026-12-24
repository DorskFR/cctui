<script lang="ts">
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import DiagnosticsGroup from './DiagnosticsGroup.svelte';
	import SettingsHistoryGroup from './SettingsHistoryGroup.svelte';
	import StorageSection from './StorageSection.svelte';
	import GuidesGroup from './GuidesGroup.svelte';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
</script>

<SettingSection id="about" icon="ⓘ" title={m.settings_row_sec_about()}>
	<DiagnosticsGroup />
	<SettingsHistoryGroup />
	{#if hasFeature('uploads')}
		<StorageSection />
	{/if}
	<GuidesGroup />
</SettingSection>
