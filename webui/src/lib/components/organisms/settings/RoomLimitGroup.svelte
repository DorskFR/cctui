<script lang="ts">
	import type { RoomLimitInfo } from '@bindings/RoomLimitInfo';
	import { Badge, Button, Input, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { roomLimit, setRoomLimit } from '#lib/queries/index.ts';
	import { autoSave, serverSave } from './serverSave.svelte.ts';
	import { sourceLabel } from './serverSettings.logic';
	import { asRoomLimitInfo } from './adminResponses';
	import { m } from '#lib/paraglide/messages.js';

	const MIN = 2;

	let info = $state<RoomLimitInfo | null>(null);
	let max = $state(0);

	function apply(raw: unknown) {
		const next = asRoomLimitInfo(raw);
		if (!next) return;
		info = next;
		max = next.max_members;
	}

	$effect(() => {
		roomLimit()
			.then(apply)
			.catch(() => {});
	});

	const valid = $derived(!!info && Number.isInteger(max) && max >= MIN && max <= info.ceiling);
	const dirty = $derived(!!info && max !== info.max_members);

	async function save(next: number | null) {
		const sent = max;
		const res = await serverSave.run(() => setRoomLimit(next));
		if (!res) return;
		if (max === sent) apply(res);
		else info = asRoomLimitInfo(res) ?? info;
	}
	autoSave(() => (dirty && valid ? max : undefined), save);
</script>

<SettingGroup title={m.settings_room_limit_title()}>
	<SettingRow
		label={m.settings_room_limit_label()}
		help={m.settings_room_limit_help({ default: info?.default_max_members ?? 32, max: info?.ceiling ?? 100 })}
		server
		admin
		journey="setting"
		journeyKey="room-limit"
	>
		<div class="ctl">
			<Input
				type="number"
				min={MIN}
				max={info?.ceiling}
				step="1"
				bind:value={max}
				aria-label={m.settings_room_limit_label()}
				data-testid="room-limit"
			/>
			{#if info && dirty && !valid}
				<Text size="xs" tone="danger" data-testid="room-limit-invalid"
					>{m.settings_room_limit_invalid({ min: MIN, max: info.ceiling })}</Text
				>
			{/if}
			{#if info}
				<div class="acts">
					<Badge size="sm">{sourceLabel(info.source)}</Badge>
					{#if info.source === 'settings'}
						<Button
							size="sm"
							variant="ghost"
							disabled={serverSave.status === 'pending'}
							onclick={() => save(null)}>{m.settings_reset()}</Button
						>
					{/if}
				</div>
			{/if}
		</div>
	</SettingRow>
</SettingGroup>

<style>
	.ctl {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		width: 100%;
	}
	.acts {
		display: flex;
		align-items: center;
		justify-content: flex-end;
		gap: var(--sp-2);
	}
</style>
