<script lang="ts">
	// Every settings page, mounted at once, one shown: the search box filters
	// across pages through the rows' own localized copy. Screens with no rows of
	// their own (the accounts board, users, dispatchers) render only on their page.
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import AppearanceSection from './AppearanceSection.svelte';
	import LayoutSection from './LayoutSection.svelte';
	import ConversationDisplaySection from './ConversationDisplaySection.svelte';
	import AboutSection from './AboutSection.svelte';
	import ProfileSection from './ProfileSection.svelte';
	import SecuritySection from './SecuritySection.svelte';
	import MachinesSection from './MachinesSection.svelte';
	import ProviderAccountsSection from './ProviderAccountsSection.svelte';
	import LaunchSection from './LaunchSection.svelte';
	import ConversationSection from './ConversationSection.svelte';
	import ContextSection from './ContextSection.svelte';
	import PrivacySection from './PrivacySection.svelte';
	import AutomationSection from './AutomationSection.svelte';
	import NotificationsSection from './NotificationsSection.svelte';
	import VoiceSection from './VoiceSection.svelte';
	import PluginsSection from './PluginsSection.svelte';
	import InstanceSection from './InstanceSection.svelte';
	import SessionVisibilityGroup from './SessionVisibilityGroup.svelte';
	import UsersSection from './UsersSection.svelte';
	import DispatchersSection from './DispatchersSection.svelte';
	import MachineAdaptersGroup from './MachineAdaptersGroup.svelte';
	import HarnessUpdateGroup from './HarnessUpdateGroup.svelte';
	import SpawnLimitsGroup from './SpawnLimitsGroup.svelte';
	import UploadsSection from './UploadsSection.svelte';
	import EventRetentionGroup from './EventRetentionGroup.svelte';
	import RoomLimitGroup from './RoomLimitGroup.svelte';
	import UpstreamHostsGroup from './UpstreamHostsGroup.svelte';
	import SpeechGroup from './SpeechGroup.svelte';
	import PluginsAdminGroup from './PluginsAdminGroup.svelte';
	import ServerStorageSection from './ServerStorageSection.svelte';
	import EditorRow from './EditorRow.svelte';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import type { SettingsPage } from './settings.logic';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { current, isAdmin }: { current: SettingsPage; isAdmin: boolean } = $props();
</script>

<div class="pg" class:on={current === 'appearance'} data-settings-page="appearance" data-journey="page" data-journey-key="appearance">
	<AppearanceSection />
	<ConversationDisplaySection />
</div>

<div class="pg" class:on={current === 'layout'} data-settings-page="layout" data-journey="page" data-journey-key="layout">
	<LayoutSection />
</div>

<div class="pg" class:on={current === 'accounts'} data-settings-page="accounts" data-journey="page" data-journey-key="accounts">
	<ProfileSection {isAdmin} active={current === 'accounts'} />
	<SecuritySection />
	{#if hasFeature('machine_spawn')}
		<MachinesSection {isAdmin} />
	{/if}
	<ProviderAccountsSection active={current === 'accounts'} />
</div>

<div class="pg" class:on={current === 'sessions'} data-settings-page="sessions" data-journey="page" data-journey-key="sessions">
	<LaunchSection />
	<ConversationSection />
	<AutomationSection />
</div>

<div class="pg" class:on={current === 'privacy'} data-settings-page="privacy" data-journey="page" data-journey-key="privacy">
	{#if hasFeature('context')}
		<ContextSection />
	{/if}
	<PrivacySection />
</div>

<div class="pg" class:on={current === 'notifications'} data-settings-page="notifications" data-journey="page" data-journey-key="notifications">
	<NotificationsSection />
	{#if hasFeature('voice')}
		<VoiceSection />
	{/if}
</div>

{#if hasFeature('plugins')}
	<div class="pg" class:on={current === 'plugins'} data-settings-page="plugins" data-journey="page" data-journey-key="plugins">
		<PluginsSection />
	</div>
{/if}

<div class="pg" class:on={current === 'about'} data-settings-page="about" data-journey="page" data-journey-key="about">
	<AboutSection />
</div>

{#if isAdmin}
	<div class="pg" class:on={current === 'instance'} data-settings-page="instance" data-journey="page" data-journey-key="instance">
		<InstanceSection {isAdmin} />
		<SettingSection id="instance-visibility" icon="◎" title={m.settings_visibility_title()} admin>
			<SessionVisibilityGroup {isAdmin} />
		</SettingSection>
		<SettingSection id="instance-machines" icon="▣" title={m.settings_sec_instance_machines()} admin>
			<SettingGroup>
				{#if hasFeature('machine_spawn')}
					<EditorRow label={m.settings_machine_adapters_label()} help={m.settings_machine_adapters_help()} admin>
						<MachineAdaptersGroup isAdmin />
					</EditorRow>
				{/if}
				{#if hasFeature('self_update')}
					<EditorRow label={m.settings_harness_update_label()} help={m.settings_harness_update_help()} admin>
						<HarnessUpdateGroup />
					</EditorRow>
				{/if}
			</SettingGroup>
		</SettingSection>
		<SettingSection id="instance-limits" icon="⇪" title={m.settings_sec_limits()} admin>
			<SettingGroup>
				{#if hasFeature('child_sessions')}
					<EditorRow label={m.settings_spawn_limits_label()} help={m.settings_spawn_limits_help()} admin>
						<SpawnLimitsGroup />
					</EditorRow>
				{/if}
				{#if hasFeature('uploads')}
					<EditorRow label={m.settings_nav_uploads()} help={m.settings_limits_desc()} admin>
						<UploadsSection {isAdmin} />
					</EditorRow>
				{/if}
				{#if hasFeature('rooms')}
					<EditorRow label={m.settings_room_limit_title()} help={m.settings_sheet_room_limit_help()} server admin>
						<RoomLimitGroup />
					</EditorRow>
				{/if}
				<EditorRow
					label={m.settings_event_retention_title()}
					help={m.settings_sheet_retention_help()}
					server
					admin
				>
					<EventRetentionGroup />
				</EditorRow>
			</SettingGroup>
		</SettingSection>
		<SettingSection id="instance-gateway" icon="⇆" title={m.settings_sec_gateway()} admin>
			<SettingGroup>
				<EditorRow label={m.settings_upstreams_label()} help={m.settings_upstreams_help()} admin>
					<UpstreamHostsGroup />
				</EditorRow>
			</SettingGroup>
		</SettingSection>
		{#if hasFeature('voice')}
			<SettingSection id="instance-integrations" icon="⚭" title={m.settings_sec_integrations()} admin>
				<SettingGroup>
					<EditorRow label={m.settings_speech_label()} help={m.settings_speech_help()} admin>
						<SpeechGroup />
					</EditorRow>
				</SettingGroup>
			</SettingSection>
		{/if}
		{#if hasFeature('plugins')}
			<SettingSection id="instance-plugins" icon="⧉" title={m.settings_nav_plugins()} admin>
				<PluginsAdminGroup {isAdmin} />
			</SettingSection>
		{/if}
		<SettingSection id="instance-operations" icon="⛁" title={m.settings_sheet_sec_operations()} admin>
			<SettingGroup>
				<EditorRow
					label={m.settings_server_storage_title()}
					help={m.settings_sheet_storage_help()}
					action={m.settings_sheet_open()}
					admin
				>
					<ServerStorageSection />
				</EditorRow>
			</SettingGroup>
		</SettingSection>
	</div>

	<div class="pg" class:on={current === 'users'} data-settings-page="users" data-journey="page" data-journey-key="users">
		<UsersSection active={current === 'users'} />
	</div>

	<div class="pg" class:on={current === 'dispatchers'} data-settings-page="dispatchers" data-journey="page" data-journey-key="dispatchers">
		<DispatchersSection active={current === 'dispatchers'} />
	</div>
{/if}

<style>
	.pg {
		display: none;
	}
	.pg.on {
		display: grid;
		gap: var(--sp-8);
	}
</style>
