<script lang="ts">
	import type { SessionListItem } from '@bindings/SessionListItem';
	import type { AutoFollowupOverride } from '@bindings/AutoFollowupOverride';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { Button, Icon, Text } from '@dorsk/tsumikit';
	import AutoFollowupOverrideFields from '#lib/components/molecules/AutoFollowupOverrideFields.svelte';
	import { clampOverride, INHERIT } from '#lib/autoFollowup.ts';
	import { endpoints } from '#lib/queries/index.ts';
	import { qk } from '#lib/queries/keys.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { contextMeter, contextTokens } from './contextMeter';

	let { session, archived }: { session: SessionListItem; archived: boolean } = $props();

	const qc = useQueryClient();
	const meter = $derived(contextMeter(session));
	const title = $derived.by(() => {
		if (!meter) return '';
		return meter.followupAt === null
			? m.autofollowup_meter_title({ label: meter.label })
			: m.autofollowup_meter_title_followup({
					label: meter.label,
					at: contextTokens(meter.followupAt)
				});
	});

	const menuId = $props.id();
	let open = $state(false);
	let draft = $state<AutoFollowupOverride>({ ...INHERIT });
	let saving = $state(false);

	function toggle() {
		if (!open) draft = clampOverride(session.auto_followup_override);
		open = !open;
	}

	async function apply() {
		saving = true;
		try {
			await endpoints.setAutoFollowup(session.id, draft);
			await qc.invalidateQueries({ queryKey: qk.sessionsAll });
			open = false;
		} catch (e) {
			toasts.error(m.autofollowup_save_failed({ error: errMessage(e) }));
		} finally {
			saving = false;
		}
	}
</script>

{#if meter}
	<div class="cm">
		<div class="cm-row">
			<Text size="xs" tone="faint">{m.provider_pill_context()}</Text>
			<button
				type="button"
				class="meter"
				data-testid="context-meter"
				{title}
				aria-label={m.autofollowup_meter_aria({ label: meter.label })}
				aria-expanded={open}
				aria-controls={menuId}
				onclick={toggle}
			>
				<Text variant="code" size="xs" tone="muted">{meter.label}</Text>
				{#if meter.fill !== null}
					<span class="bar" aria-hidden="true">
						<span class="fill" style:width="{meter.fill * 100}%"></span>
						{#if meter.mark !== null}
							<span class="mark" data-testid="context-meter-mark" style:left="{meter.mark * 100}%"></span>
						{/if}
					</span>
				{/if}
				<Icon name={open ? 'chevron-up' : 'chevron-down'} size={12} />
			</button>
		</div>
		{#if open}
			<div class="menu" id={menuId} data-testid="context-meter-menu">
				<Text size="xs" tone="faint" as="div">{title}</Text>
				<Text size="sm" weight="semibold" as="div">{m.autofollowup_session_title()}</Text>
				<AutoFollowupOverrideFields
					value={draft}
					onchange={(next) => (draft = next)}
					windowKnown={(session.context_window ?? null) !== null}
				/>
				<div class="actions">
					<Button size="sm" variant="primary" disabled={saving || archived} onclick={() => void apply()}
						>{m.common_apply()}</Button
					>
				</div>
			</div>
		{/if}
	</div>
{/if}

<style>
	.cm {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
	}
	.cm-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: var(--sp-3);
		min-width: 0;
	}
	.meter {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-1);
		min-width: 0;
		padding: var(--sp-0-5) var(--sp-1);
		border: 0;
		border-radius: var(--r-sm);
		background: none;
		color: var(--text-muted);
		font: inherit;
		white-space: nowrap;
		cursor: pointer;
	}
	.meter:hover,
	.meter[aria-expanded='true'] {
		background: var(--bg-elevated-2);
	}
	.bar {
		position: relative;
		display: inline-block;
		width: 2.5rem;
		height: 4px;
		border-radius: 2px;
		background: var(--border);
	}
	.fill {
		position: absolute;
		inset: 0 auto 0 0;
		border-radius: 2px;
		background: var(--text-faint);
	}
	.mark {
		position: absolute;
		top: -2px;
		bottom: -2px;
		width: 2px;
		margin-left: -1px;
		background: var(--warn);
	}
	.menu {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
	}
	.actions {
		display: flex;
		justify-content: flex-end;
	}
</style>
