<script lang="ts">
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import AccessPanel from '#lib/components/organisms/access/AccessPanel.svelte';
	import DispatchersPanel from '#lib/components/organisms/DispatchersPanel.svelte';
	import EditorRow from './EditorRow.svelte';
	import SessionVisibilityGroup from './SessionVisibilityGroup.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let { isAdmin = false, active = false }: { isAdmin?: boolean; active?: boolean } = $props();

	let usersOpen = $state(false);
	let dispatchersOpen = $state(false);
	$effect(() => {
		if (!active) return;
		const follow = () => {
			if (location.hash === '#instance-users-list') usersOpen = true;
			if (location.hash === '#instance-dispatchers') dispatchersOpen = true;
		};
		follow();
		addEventListener('hashchange', follow);
		return () => removeEventListener('hashchange', follow);
	});
</script>

<SettingSection id="instance-users" icon="◎" title={m.settings_sec_users()} admin>
	<SettingGroup>
		<EditorRow
			label={m.settings_nav_users()}
			help={m.settings_users_help()}
			action={m.settings_sheet_open()}
			size="xl"
			bind:open={usersOpen}
			journey="page"
			journeyKey="users"
		>
			{#if active}
				<div id="instance-users-list"><AccessPanel /></div>
			{/if}
		</EditorRow>
		<EditorRow
			label={m.settings_nav_dispatchers()}
			help={m.settings_dispatchers_help()}
			action={m.settings_sheet_open()}
			size="xl"
			bind:open={dispatchersOpen}
			journey="page"
			journeyKey="dispatchers"
		>
			{#if active}
				<div id="instance-dispatchers"><DispatchersPanel heading={false} /></div>
			{/if}
		</EditorRow>
	</SettingGroup>
	<SessionVisibilityGroup {isAdmin} />
</SettingSection>
