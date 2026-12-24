<script lang="ts">
	import type { SettingsVersion } from '@bindings/SettingsVersion';
	import { Button, Icon, Modal, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { formatBytes } from '#lib/netstats.svelte.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { getLocale } from '#lib/paraglide/runtime.js';

	let open = $state(false);
	let versions = $state<SettingsVersion[] | null>(null);
	let error = $state<string | null>(null);
	let restoring = $state(false);

	const at = (iso: string) =>
		new Date(iso).toLocaleString(getLocale(), { dateStyle: 'medium', timeStyle: 'short' });
	const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

	async function show() {
		open = true;
		versions = null;
		error = null;
		try {
			versions = (await settings.history()).versions;
		} catch (e) {
			error = message(e);
		}
	}

	async function restore(version: SettingsVersion) {
		restoring = true;
		error = null;
		try {
			await settings.restore(version.id);
			toasts.ok(m.settings_history_restored({ date: at(version.saved_at) }));
			open = false;
		} catch (e) {
			error = message(e);
		} finally {
			restoring = false;
		}
	}
</script>

<SettingGroup>
	<SettingRow label={m.settings_history_label()} help={m.settings_history_help()} selfLabelled inline>
		<Button
			size="sm"
			variant="ghost"
			aria-label={m.settings_history_label()}
			title={m.settings_history_label()}
			onclick={show}
		>
			<Icon name="clock" size={14} />
		</Button>
	</SettingRow>
</SettingGroup>

{#if open}
	<Modal title={m.settings_history_label()} size="sm" busy={restoring} onclose={() => (open = false)}>
		{#snippet body()}
			{#if error}
				<div role="alert"><Text size="sm" tone="danger">{error}</Text></div>
			{/if}
			{#if versions?.length}
				<ul data-settings-history>
					{#each versions as v (v.id)}
						<li>
							<Text size="sm" numeric title={m.settings_history_until({ date: at(v.replaced_at) })}>
								{at(v.saved_at)}
							</Text>
							<span class="size"><Text size="xs" tone="faint" numeric>{formatBytes(v.bytes)}</Text></span>
							<Button
								size="sm"
								variant="ghost"
								disabled={restoring || settings.saveStatus === 'pending'}
								aria-label={m.settings_history_restore_version({ date: at(v.saved_at) })}
								onclick={() => restore(v)}
							>
								{m.settings_history_restore()}
							</Button>
						</li>
					{/each}
				</ul>
			{:else if !error}
				<Text size="sm" tone="muted">
					{versions ? m.settings_history_empty() : m.common_loading()}
				</Text>
			{/if}
		{/snippet}
	</Modal>
{/if}

<style>
	ul {
		display: flex;
		flex-direction: column;
		margin: 0;
		padding: 0;
		list-style: none;
	}
	li {
		display: flex;
		align-items: center;
		gap: var(--sp-3);
		min-height: 2.75rem;
	}
	.size {
		display: flex;
		margin-left: auto;
	}
</style>
