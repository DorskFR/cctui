<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import type { LockedSetting } from '@bindings/LockedSetting';
	import { Button, Icon, Modal, Spinner, Switch, Text } from '@dorsk/tsumikit';
	import { errMessage } from '#lib/api.ts';
	import { hasFeature } from '#lib/features.svelte.ts';
	import { useSessionActions } from '#lib/queries/index.ts';
	import { useSessionSettings, useSessionSettingsActions } from '#lib/queries/sessionSettings.ts';
	import { useToolGuard, useToolGuardActions } from '#lib/queries/toolGuard.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		session,
		onkeepalive,
		onclose
	}: { session: SessionListItem; onkeepalive: () => void; onclose: () => void } = $props();

	const settingsQ = useSessionSettings(() => session.id);
	const guardQ = useToolGuard(() => session.id);
	const own = useSessionSettingsActions();
	const guard = useToolGuardActions();
	const actions = useSessionActions();
	let busy = $state(false);

	const s = $derived(settingsQ.data);
	const claude = $derived(session.adapter_id === 'claude-code');
	const LOCKED: Record<LockedSetting, () => string> = {
		hook_policy: m.session_settings_hooks,
		soft_limits: m.session_settings_limits,
		secret_scrubbing: m.session_settings_scrubbing
	};

	async function change(run: () => Promise<unknown>) {
		busy = true;
		try {
			await run();
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			busy = false;
		}
	}
</script>

{#snippet row(key: string, label: string, help: string, on: boolean, set: (on: boolean) => Promise<unknown>, disabled = false)}
	<div class="row" data-setting={key}>
		<div class="text">
			<Text as="div" size="sm">{label}</Text>
			{#if help}<Text as="div" size="xs" tone="faint">{help}</Text>{/if}
		</div>
		<Switch
			size="sm"
			{label}
			disabled={busy || disabled}
			bind:checked={() => on, (next: boolean) => void change(() => set(next))}
		/>
	</div>
{/snippet}

<Modal title={m.session_settings_title()} {onclose}>
	{#snippet body()}
		{#if settingsQ.isLoading}
			<Spinner />
		{:else if settingsQ.error || !s}
			<Text tone="danger" size="sm">{errMessage(settingsQ.error)}</Text>
		{:else}
			<div class="list">
				{#if hasFeature('context')}
					{@render row('rules', m.session_settings_rules(), m.session_settings_rules_help(), !s.skip_rules, (on) =>
						own.set(session.id, { skip_rules: !on })
					)}
				{/if}
				{#if claude && s.worktrees_blocked}
					{@render row(
						'worktrees',
						m.session_settings_worktrees(),
						m.session_settings_worktrees_help(),
						!s.allow_worktrees,
						(on) => own.set(session.id, { allow_worktrees: !on })
					)}
				{/if}
				{#if guardQ.data && (guardQ.data.policy_active || guardQ.data.bypass)}
					{@render row(
						'words',
						m.session_settings_words(),
						m.session_settings_words_help(),
						!guardQ.data.bypass,
						(on) => guard.set(session.id, !on),
						!guardQ.data.can_toggle
					)}
				{/if}
				{@render row('archive', m.session_settings_archive(), '', !!session.archive_when_done, (on) =>
					actions.setAutoArchive(session.id, on)
				)}
				{#if hasFeature('automation')}
					<div class="row" data-setting="keepalive">
						<div class="text"><Text as="div" size="sm">{m.session_settings_keepalive()}</Text></div>
						<Button size="sm" variant="ghost" onclick={onkeepalive}
							>{session.keepalive ? m.session_settings_on() : m.session_settings_off()} · {m.session_settings_change()}</Button
						>
					</div>
				{/if}
			</div>
			<div class="list locked" data-locked>
				<Text as="div" size="xs" weight="medium">{m.session_settings_locked()}</Text>
				<Text as="div" size="xs" tone="faint">{m.session_settings_locked_help()}</Text>
				{#each s.locked as l (l.setting)}
					<div class="row" data-setting={l.setting}>
						<Text as="div" size="sm" tone="muted">{LOCKED[l.setting]?.() ?? l.setting}</Text>
						<span class="state">
							<Text as="span" size="xs" tone="faint"
								>{l.on ? m.session_settings_on() : m.session_settings_off()}</Text
							>
							<Icon name="lock" size={12} style="margin:0" />
						</span>
					</div>
				{/each}
			</div>
		{/if}
	{/snippet}
	{#snippet footer()}
		<Button size="sm" variant="ghost" onclick={onclose}>{m.common_close()}</Button>
	{/snippet}
</Modal>

<style>
	.list {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
	}
	.locked {
		margin-top: var(--sp-4);
	}
	.row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-3);
		min-width: 0;
	}
	.text {
		min-width: 0;
	}
	.state {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		flex: none;
		color: var(--text-faint);
	}
</style>
