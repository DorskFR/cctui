<script lang="ts">
	import { Switch } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import EditorRow from './EditorRow.svelte';

	let { state }: { state: { on: boolean } } = $props();
</script>

<SettingSection id="host" icon="·" title="Host">
	<SettingGroup>
		<SettingRow label="Plain row" help="Short help" info="The longer story">
			<Switch label="Plain row" />
		</SettingRow>
		<EditorRow label="Macros" help="2 macros" info="Saved prompts you can run">
			<SettingGroup>
				<SettingRow label="Deploy staging">
					<Switch label="Deploy staging" bind:checked={() => state.on, (v) => (state.on = v)} />
				</SettingRow>
			</SettingGroup>
		</EditorRow>
	</SettingGroup>
</SettingSection>
