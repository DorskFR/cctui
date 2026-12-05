<script lang="ts">
	import { Button, ConfirmModal } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { resetGuides } from '#lib/guides.ts';
	import { GUIDES_ROUTE } from '#lib/journey.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let confirming = $state(false);

	function reset() {
		resetGuides();
		toasts.ok(m.settings_guides_reset_done());
	}
</script>

<SettingGroup title={m.settings_guides_title()}>
	<SettingRow label={m.settings_help_open_label()} help={m.settings_help_open_help()} selfLabelled>
		<Button as="a" size="sm" href={GUIDES_ROUTE} data-journey="open-help">{m.settings_help_open()}</Button>
	</SettingRow>
	<SettingRow label={m.settings_guides_reset_label()} help={m.settings_guides_reset_help()} selfLabelled>
		<Button size="sm" variant="danger" onclick={() => (confirming = true)}>
			{m.settings_guides_reset()}
		</Button>
	</SettingRow>
</SettingGroup>

<ConfirmModal
	bind:open={confirming}
	tone="danger"
	title={m.settings_guides_reset_confirm_title()}
	message={m.settings_guides_reset_confirm_message()}
	confirmLabel={m.settings_guides_reset_confirm()}
	cancelLabel={m.settings_guides_cancel()}
	onconfirm={reset}
/>
