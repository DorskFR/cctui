<script lang="ts">
	import { Badge, Button, EmptyState, Input, SegmentedControl, Switch, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import { endpoints } from '#lib/queries/index.ts';
	import { harnessLabel } from '#lib/harnesses.ts';
	import { harnessTable } from '#lib/harnesses.svelte.ts';
	import type { CodexSandbox } from '@bindings/CodexSandbox';
	import type { HarnessAutoupdateInfo } from '@bindings/HarnessAutoupdateInfo';
	import type { HarnessUpdatePolicy } from '@bindings/HarnessUpdatePolicy';
	import type { HarnessVersion } from '@bindings/HarnessVersion';
	import type { HarnessVersions } from '@bindings/HarnessVersions';
	import type { MachineHarnessInfo } from '@bindings/MachineHarnessInfo';
	import { DRAIN_RESTARTABLE, deniedHealth, versionSkew } from '#lib/harnessHealth.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { autoSave, serverSave } from './serverSave.svelte.ts';
	import { asHarnessAutoupdateInfo } from './adminResponses';

	const DEFAULT_HARNESSES = ['claude-code', 'codex'];
	const CODEX_SANDBOX_DOCS =
		'https://github.com/DorskFR/cctui/blob/main/docs/codex-sandbox.md';
	const DEFAULT_POLICY: HarnessUpdatePolicy = {
		enabled: false,
		interval_hours: 24,
		harnesses: [...DEFAULT_HARNESSES]
	};
	const harnessIds = $derived(harnessTable().map((h) => h.id));

	let info = $state<HarnessAutoupdateInfo | null>(null);
	let enabled = $state(false);
	let hours = $state('24');
	let harnesses = $state<string[]>([...DEFAULT_HARNESSES]);

	let malformed = $state(false);
	function apply(raw: unknown) {
		const next = asHarnessAutoupdateInfo(raw);
		malformed = !next;
		if (!next) return;
		info = next;
		const p = next.instance ?? DEFAULT_POLICY;
		enabled = p.enabled;
		hours = String(p.interval_hours);
		harnesses = [...p.harnesses];
	}

	$effect(() => {
		endpoints
			.harnessAutoupdate()
			.then(apply)
			.catch(() => {});
	});

	const normalize = (p: HarnessUpdatePolicy): HarnessUpdatePolicy => ({
		enabled: p.enabled,
		interval_hours: p.interval_hours,
		harnesses: harnessIds.filter((h) => p.harnesses.includes(h))
	});
	const draft = $derived<HarnessUpdatePolicy>(
		normalize({ enabled, interval_hours: Math.max(1, Math.floor(Number(hours) || 24)), harnesses })
	);
	const dirty = $derived(
		JSON.stringify(draft) !== JSON.stringify(normalize(info?.instance ?? DEFAULT_POLICY))
	);

	async function run(call: () => Promise<HarnessAutoupdateInfo>) {
		const sent = JSON.stringify(draft);
		const res = await serverSave.run(call);
		if (!res) return;
		if (JSON.stringify(draft) === sent) apply(res);
		else info = asHarnessAutoupdateInfo(res) ?? info;
	}
	autoSave(
		() => (info && dirty ? draft : undefined),
		(next) => run(() => endpoints.setHarnessAutoupdate(next))
	);

	function toggleHarness(h: string, on: boolean) {
		harnesses = on ? [...new Set([...harnesses, h])] : harnesses.filter((x) => x !== h);
	}

	const overrideOptions = $derived(
		[
			{ value: 'inherit', label: m.settings_harness_update_inherit() },
			{ value: 'on', label: m.settings_harness_update_on() },
			{ value: 'off', label: m.settings_harness_update_off() }
		].map((o) => ({ ...o, disabled: serverSave.status === 'pending' }))
	);

	function overrideValue(row: MachineHarnessInfo): string {
		if (!row.policy) return 'inherit';
		return row.policy.enabled ? 'on' : 'off';
	}

	function setOverride(row: MachineHarnessInfo, value: string) {
		const base = info?.instance ?? DEFAULT_POLICY;
		const policy = value === 'inherit' ? null : { ...base, enabled: value === 'on' };
		run(() => endpoints.setMachineHarnessAutoupdate(row.machine_id, policy));
	}

	let restarting = $state<string | null>(null);

	async function restartWhenIdle(row: MachineHarnessInfo, harness: string) {
		restarting = `${row.machine_id}:${harness}`;
		try {
			await endpoints.restartHarness(row.machine_id, harness);
			toasts.ok(m.settings_harness_restart_requested({ harness, name: row.name }));
		} catch (e) {
			toasts.error(e instanceof Error ? e.message : String(e));
		} finally {
			restarting = null;
		}
	}

	function brokenSandbox(
		s: CodexSandbox | null | undefined
	): Exclude<CodexSandbox, { state: 'ok' }> | null {
		return s && s.state !== 'ok' ? s : null;
	}

	function versions(v: HarnessVersion | null | undefined): string {
		if (!v) return '—';
		if (!v.daemon || v.daemon === v.cli) return v.cli ?? '—';
		return `${v.cli ?? '?'} / ${v.daemon}`;
	}

	/** Every harness in the table, then any the machine reported beyond it. */
	function versionLines(all: HarnessVersions): string {
		const extra = Object.keys(all).filter((id) => !harnessIds.includes(id));
		return [...harnessIds, ...extra]
			.map((id) => `${harnessLabel(id, harnessTable())} ${versions(all[id])}`)
			.join(' · ');
	}
</script>

<SettingGroup title={m.settings_harness_update_label()}>
	{#if malformed}
		<EmptyState size="compact" title={m.settings_sheet_admin_empty()} />
	{:else}
		<SettingRow label={m.settings_harness_update_enable()} help={m.settings_harness_update_help()} server admin>
			<Switch bind:checked={enabled} label={m.settings_harness_update_enable()} />
		</SettingRow>
		<SettingRow label={m.settings_harness_update_interval()} server admin>
			<Input bind:value={hours} inputmode="numeric" style="width:100%" />
		</SettingRow>
		{#each harnessIds as h (h)}
			<SettingRow label={harnessLabel(h, harnessTable())} server admin selfLabelled>
				<Switch
					label={harnessLabel(h, harnessTable())}
					bind:checked={() => harnesses.includes(h), (on) => toggleHarness(h, on)}
				/>
			</SettingRow>
		{/each}

		{#if info && info.machines.length > 0}
			<SettingRow label={m.settings_harness_update_machines()} wide selfLabelled>
				<ul class="machines">
					{#each info.machines as row (row.machine_id)}
						<li class="machine">
							<Text size="sm">{row.name}</Text>
							<SegmentedControl
								options={overrideOptions}
								label={m.settings_harness_update_override({ name: row.name })}
								value={overrideValue(row)}
								onchange={(v) => setOverride(row, v)}
							/>
							{#if row.report}
								<Text size="xs" tone="faint" numeric>
									{versionLines(row.report.versions)}
								</Text>
								{#if row.report.managed_by_image}
									<Badge>{m.settings_harness_update_managed_by_image()}</Badge>
								{/if}
								{#if deniedHealth(row.report)}
									{@const denied = deniedHealth(row.report)!}
									<Badge tone="danger" size="sm" border>
										{m.settings_machine_health_denied({ name: row.name })}
									</Badge>
									<Text size="xs" tone="faint" variant="code">{denied.detail}</Text>
								{/if}
								{#if row.report.launcher_missing}
									<Badge tone="warn" size="sm" border>
										{m.settings_machine_launcher_missing({ name: row.name })}
									</Badge>
								{/if}
								{#each versionSkew(row.report.versions) as skew (skew.harness)}
									<Badge tone="warn" size="sm" border>
										{m.settings_harness_skew({
											harness: harnessLabel(skew.harness, harnessTable()),
											daemon: skew.daemon,
											cli: skew.cli
										})}
									</Badge>
									{#if DRAIN_RESTARTABLE.has(skew.harness)}
										<Button
											size="sm"
											disabled={serverSave.status === 'pending' || restarting !== null}
											onclick={() => restartWhenIdle(row, skew.harness)}
										>
											{m.settings_harness_restart_when_idle()}
										</Button>
									{/if}
								{/each}
								{#if brokenSandbox(row.report.codex_sandbox)}
									{@const sandbox = brokenSandbox(row.report.codex_sandbox)!}
									<Badge tone="danger" size="sm" border>
										{sandbox.state === 'userns_denied'
											? m.settings_codex_sandbox_userns_denied()
											: m.settings_codex_sandbox_unknown()}
									</Badge>
									<Text size="xs" tone="faint" variant="code">{sandbox.detail}</Text>
									{#if sandbox.state === 'userns_denied'}
										<a href={CODEX_SANDBOX_DOCS} target="_blank" rel="noreferrer noopener">
											<Text size="xs">{m.settings_codex_sandbox_help()}</Text>
										</a>
									{/if}
								{/if}
								{#each row.report.outcomes as o (o.harness)}
									<Text size="xs" tone={o.outcome.startsWith('failed') ? 'danger' : 'faint'}>
										{o.harness}: {o.outcome}
									</Text>
								{/each}
							{:else}
								<Text size="xs" tone="faint">{m.settings_harness_update_no_report()}</Text>
							{/if}
						</li>
					{/each}
				</ul>
			</SettingRow>
		{/if}
	{/if}
</SettingGroup>

<style>
	.machines {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.machine {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		flex-wrap: wrap;
	}
</style>
