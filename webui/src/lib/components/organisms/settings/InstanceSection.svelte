<script lang="ts">
	// Settings › Instance › General: the instance name shown in the header,
	// the machine the self-update agent runs on, and server-wide sign-in.
	// Values live in `instance_settings`, not in the per-user blob; the name is
	// read back through /version so the header and tab title pick it up on the
	// next refetch.
	import { Button, Input, SegmentedControl } from '@dorsk/tsumikit';
	import { useQueryClient } from '@tanstack/svelte-query';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import MachinePicker from '#lib/components/molecules/MachinePicker.svelte';
	import PasskeySignInGroup from './PasskeySignInGroup.svelte';
	import EditorRow from './EditorRow.svelte';
	import { useVersion, useAllMachines, endpoints, qk } from '#lib/queries/index.ts';
	import type { SelfUpdateTargetInfo } from '@bindings/SelfUpdateTargetInfo';
	import { autoSave, serverSave } from './serverSave.svelte.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { isAdmin = false }: { isAdmin?: boolean } = $props();
	const selfUpdate = $derived(hasFeature('self_update'));

	const version = useVersion();
	const qc = useQueryClient();

	let instanceDraft = $state('');
	let instanceEditing = $state(false);
	// The name just written, until /version catches up with it.
	let instanceSaved = $state<string | null>(null);
	$effect(() => {
		void version.data;
		instanceSaved = null;
	});
	const savedName = $derived(instanceSaved ?? version.data?.instance_name ?? '');
	$effect(() => {
		const saved = savedName;
		if (!instanceEditing) instanceDraft = saved;
	});
	const instanceDirty = $derived(instanceDraft.trim() !== savedName);

	let instanceSending: string | null = null;
	async function saveInstanceName() {
		const name = instanceDraft.trim();
		if (!instanceDirty || name === instanceSending) return;
		instanceSending = name;
		try {
			await serverSave.run(async () => {
				await endpoints.updateInstance(name || null);
				instanceSaved = name;
				await qc.invalidateQueries({ queryKey: qk.version });
			});
		} finally {
			instanceSending = null;
		}
	}
	autoSave(
		() => (instanceDirty ? instanceDraft.trim() : undefined),
		() => saveInstanceName()
	);

	// Self-update target: which enrolled machine + directory the "Update"
	// button hands the deployment to. The server never learns how cctui is
	// deployed there — the agent reads that machine's own notes.
	const allMachines = useAllMachines(() => isAdmin);
	let suTarget = $state<SelfUpdateTargetInfo | null>(null);
	let suMachine = $state('');
	let suDir = $state('');
	let suAdapter = $state('claude-code');
	function applyTarget(info: SelfUpdateTargetInfo) {
		suTarget = info;
		suMachine = info.target?.machine_id ?? '';
		suDir = info.target?.working_dir ?? '';
		suAdapter = info.target?.adapter_id ?? 'claude-code';
	}
	$effect(() => {
		if (!isAdmin || !selfUpdate) return;
		endpoints
			.selfUpdateTarget()
			.then(applyTarget)
			.catch(() => {});
	});
	const suDirty = $derived(
		suTarget !== null &&
			(suMachine !== (suTarget.target?.machine_id ?? '') ||
				suDir.trim() !== (suTarget.target?.working_dir ?? '') ||
				suAdapter !== (suTarget.target?.adapter_id ?? 'claude-code'))
	);
	const suValid = $derived(suMachine !== '' && suDir.trim() !== '');
	const ADAPTERS = [
		{ value: 'claude-code', label: 'claude-code' },
		{ value: 'codex', label: 'codex' }
	];
	const suSummary = $derived.by(() => {
		const t = suTarget?.target;
		if (!t) return m.settings_sheet_self_update_unset();
		const machine = allMachines.data?.find((r) => r.id === t.machine_id);
		return [machine?.display_name ?? machine?.name ?? t.machine_id, t.working_dir, t.adapter_id].join(' · ');
	});

	type Target = { machine_id: string; working_dir: string; adapter_id: string };
	async function saveSelfUpdateTarget(target: Target | null) {
		const info = await serverSave.run(() => endpoints.setSelfUpdateTarget(target));
		if (!info) return;
		suTarget = info;
		if (!target) applyTarget(info);
		qc.invalidateQueries({ queryKey: qk.version });
	}
	autoSave<Target>(
		() =>
			suDirty && suValid
				? { machine_id: suMachine, working_dir: suDir.trim(), adapter_id: suAdapter }
				: undefined,
		saveSelfUpdateTarget
	);
</script>

<SettingSection id="instance-general" icon="⚙" title={m.settings_sec_general()} admin>
	{#if isAdmin}
		<SettingGroup>
			<SettingRow
				label={m.settings_admin_instance_name_label()}
				help={m.settings_admin_instance_name_help()}
				server
				admin
			>
				<Input
					bind:value={instanceDraft}
					maxlength={48}
					grow
					placeholder={m.settings_admin_instance_name_placeholder()}
					aria-label={m.settings_admin_instance_name_label()}
					onfocus={() => (instanceEditing = true)}
					onblur={() => {
						void saveInstanceName().finally(() => (instanceEditing = false));
					}}
					onkeydown={(e: KeyboardEvent) => {
						if (e.key === 'Enter') void saveInstanceName();
					}}
				/>
			</SettingRow>
		</SettingGroup>
		{#if selfUpdate}
			<SettingGroup>
				<EditorRow
					label={m.settings_self_update_label()}
					help={suSummary}
					info={suTarget?.source === 'env'
						? `${m.settings_self_update_help()} ${m.settings_self_update_from_env()}`
						: m.settings_self_update_help()}
					server
					admin
				>
					<SettingGroup>
						{#if allMachines.data}
							<SettingRow label={m.settings_self_update_machine()} selfLabelled>
								<MachinePicker
									bind:value={suMachine}
									machines={allMachines.data}
									label={m.settings_self_update_machine()}
									variant="field"
								/>
							</SettingRow>
						{/if}
						<SettingRow label={m.settings_self_update_dir()}>
							<Input bind:value={suDir} style="width:100%" placeholder={m.settings_self_update_dir_placeholder()} />
						</SettingRow>
						<SettingRow label={m.settings_self_update_adapter()} selfLabelled>
							<SegmentedControl
								options={ADAPTERS}
								label={m.settings_self_update_adapter()}
								bind:value={suAdapter}
							/>
						</SettingRow>
						{#if suTarget?.source === 'settings'}
							<SettingRow label={m.settings_self_update_clear()} selfLabelled>
								<Button
									size="sm"
									disabled={serverSave.status === 'pending'}
									onclick={() => saveSelfUpdateTarget(null)}
								>
									{m.settings_self_update_clear()}
								</Button>
							</SettingRow>
						{/if}
					</SettingGroup>
				</EditorRow>
			</SettingGroup>
		{/if}
		{#if hasFeature('passkeys')}
			<PasskeySignInGroup />
		{/if}
	{/if}
</SettingSection>
