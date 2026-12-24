<script lang="ts">
	import { Button, EmptyState, Input, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { endpoints } from '#lib/queries/index.ts';
	import type { SettingSource } from '@bindings/SettingSource';
	import type { SpawnDefaults } from '@bindings/SpawnDefaults';
	import { autoSave, serverSave, serverSetting } from './serverSave.svelte.ts';
	import { asSpawnDefaultsInfo } from './adminResponses';
	import { m } from '#lib/paraglide/messages.js';
	import { limitLabel, parseSpawnDraft, sourceLabel } from './serverSettings.logic';

	type Field = keyof SpawnDefaults;
	const FIELDS: { key: Field; label: () => string }[] = [
		{ key: 'max_children', label: m.settings_spawn_max_children },
		{ key: 'max_depth', label: m.settings_spawn_max_depth },
		{ key: 'max_tree_budget_usd', label: m.settings_spawn_max_budget }
	];

	let draft = $state<Record<Field, string>>({ max_children: '', max_depth: '', max_tree_budget_usd: '' });
	const setting = serverSetting({
		read: endpoints.spawnDefaults,
		parse: asSpawnDefaultsInfo,
		fill: (i) => {
			for (const { key } of FIELDS) draft[key] = i.settings[key]?.toString() ?? '';
		},
		draft: () => draft
	});
	const info = $derived(setting.info);

	const parsed = $derived(parseSpawnDraft(draft));
	const dirty = $derived(
		!!info && FIELDS.some(({ key }) => draft[key].trim() !== (info?.settings[key]?.toString() ?? ''))
	);

	const save = (next: SpawnDefaults) => setting.save(() => endpoints.setSpawnDefaults(next));
	autoSave(() => (dirty && parsed ? parsed : undefined), save);

	function effective(key: Field): string {
		if (!info) return '';
		const source: SettingSource = info.sources[key];
		return m.settings_spawn_effective({ value: limitLabel(info.effective[key]), source: sourceLabel(source) });
	}

	function fallback(key: Field): string {
		if (!info) return '';
		return limitLabel(info.env[key] ?? info.defaults[key]);
	}
</script>

<div id="spawn-limits">
	{#if setting.malformed}
		<EmptyState size="compact" title={m.settings_sheet_admin_empty()} />
	{:else}
		<SettingGroup title={m.settings_spawn_limits_label()}>
			<SettingRow label={m.settings_spawn_limits_label()} help={m.settings_spawn_limits_help()} server admin wide selfLabelled>
				<div class="fields">
					{#each FIELDS as f (f.key)}
						<div class="field">
							<Text size="sm">{f.label()}</Text>
							<Input
								bind:value={draft[f.key]}
								inputmode={f.key === 'max_tree_budget_usd' ? 'decimal' : 'numeric'}
								placeholder={fallback(f.key)}
								aria-label={f.label()}
							/>
							<Text size="xs" tone="faint" numeric>{effective(f.key)}</Text>
							{#if info?.sources[f.key] === 'settings'}
								<Button
									size="sm"
									variant="ghost"
									disabled={serverSave.status === 'pending'}
									title={m.settings_upstreams_reset_help()}
									onclick={() => info && save({ ...info.settings, [f.key]: null })}
								>
									{m.settings_reset()}
								</Button>
							{/if}
						</div>
					{/each}
					{#if !parsed}
						<Text size="xs" tone="danger">{m.settings_spawn_limits_invalid()}</Text>
					{/if}
				</div>
			</SettingRow>
		</SettingGroup>
	{/if}
</div>

<style>
	.fields {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
	}
	.field {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		flex-wrap: wrap;
	}
</style>
