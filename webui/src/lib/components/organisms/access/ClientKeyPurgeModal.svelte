<script lang="ts">
	import type { ApiKeyRow } from '@bindings/ApiKeyRow';
	import type { PurgeSession } from '@bindings/PurgeSession';
	import { Badge, Button, Field, Modal, Select, Text, Timestamp } from '@dorsk/tsumikit';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { useClientKeyPurge, useUserActions } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { PURGE_HOURS, purgeAfter, purgeReason } from './client-purge.ts';

	let {
		userId,
		key,
		canManage,
		onclose
	}: {
		userId: string;
		key: ApiKeyRow;
		canManage: boolean;
		onclose: () => void;
	} = $props();

	const purge = useClientKeyPurge(
		() => userId,
		() => key.id
	);
	const actions = useUserActions();
	const now = $derived(purge.data);
	const saved = $derived(now?.delete_after_hours ?? null);
	let chosen = $state<string | null>(null);
	const value = $derived(chosen ?? (saved === null ? '' : String(saved)));
	const changed = $derived(value !== (saved === null ? '' : String(saved)));
	const options = $derived(
		saved === null || PURGE_HOURS.some((h) => h === saved) ? [...PURGE_HOURS] : [saved, ...PURGE_HOURS]
	);
	let busy = $state(false);

	const goes = $derived((now?.sessions ?? []).filter((s) => s.state !== 'kept'));
	const stays = $derived((now?.sessions ?? []).filter((s) => s.state === 'kept'));
	/** The server's own number: it lists the latest sessions only. */
	const going = $derived(now ? now.due + now.deleting + now.silent : 0);
	const unlisted = $derived(!!now && going + now.kept > now.sessions.length);
	const pictures = $derived(goes.reduce((n, s) => n + s.pictures, 0));
	const name = (s: PurgeSession) => s.name ?? s.session_id.slice(0, 8);

	async function run(what: () => Promise<unknown>, done: string) {
		busy = true;
		try {
			await what();
			chosen = null;
			toasts.ok(done);
		} catch (e) {
			toasts.error(errMessage(e));
		} finally {
			busy = false;
		}
	}
	const save = () =>
		run(
			() => actions.setClientKeyPurge(userId, key.id, value === '' ? null : Number(value)),
			m.client_purge_saved()
		);
	const confirm = () =>
		run(() => actions.confirmClientKeyPurge(userId, key.id, saved ?? 0), m.client_purge_confirmed_toast());
</script>

{#snippet rows(list: PurgeSession[])}
	<ul class="rows">
		{#each list as s (s.session_id)}
			<li data-state={s.state}>
				<span class="top">
					<Text size="sm" truncate title={name(s)}>{name(s)}</Text>
					{#if s.state === 'silent'}<Badge size="xs" tone="warn">{m.client_purge_silent()}</Badge>{/if}
					{#if s.state === 'deleting'}<Badge size="xs">{m.client_purge_deleting()}</Badge>{/if}
					<span class="when"><Timestamp value={s.last_activity} mode="relative" size="xs" tone="faint" /></span>
				</span>
				{#if s.state === 'silent' && s.asked_at}
					<Text size="xs" tone="warn"
						>{m.client_purge_silent_since()} <Timestamp value={s.asked_at} mode="relative" tone="inherit" /></Text
					>
				{:else if s.state === 'kept'}
					<Text size="xs" tone="muted">{purgeReason(s.reason)}</Text>
				{/if}
			</li>
		{/each}
	</ul>
{/snippet}

<Modal title={m.client_purge_title({ key: key.label ?? '' })} size="sm" {onclose}>
	{#snippet body()}
		<div class="fields">
			<Field label={m.client_purge_field()} hint={m.client_purge_help()}>
				<Select {value} disabled={!canManage || busy} onchange={(e) => (chosen = e.currentTarget.value)}>
					<option value="">{m.client_purge_never()}</option>
					{#each options as h (h)}<option value={String(h)}>{purgeAfter(h)}</option>{/each}
				</Select>
			</Field>
			{#if purge.isError}
				<Text size="sm" tone="danger">{errMessage(purge.error)}</Text>
			{:else if now && saved !== null && !changed}
				<Text size="sm" tone={now.confirmed_at ? 'muted' : 'warn'} data-part="purge-standing">
					{now.confirmed_at ? m.client_purge_on() : m.client_purge_waits()}
				</Text>
				<section>
					<Text as="p" size="sm" weight="semibold" data-part="purge-goes"
						>{now.confirmed_at ? m.client_purge_goes_now({ count: going, pictures }) : m.client_purge_goes({ count: going, pictures })}</Text
					>
					{#if unlisted}
						<Text as="p" size="sm" tone="muted" data-part="purge-unlisted">{m.client_purge_latest({ count: now.sessions.length })}</Text>
					{/if}
					{@render rows(goes)}
				</section>
				{#if now.kept > 0}
					<details>
						<summary><Text as="span" size="sm">{m.client_purge_stays({ count: now.kept })}</Text></summary>
						{@render rows(stays)}
					</details>
				{/if}
				<Text size="xs" tone="muted">{m.client_purge_reach()}</Text>
			{/if}
		</div>
	{/snippet}
	{#snippet footer()}
		<Button onclick={onclose}>{m.common_close()}</Button>
		{#if canManage && changed}
			<Button variant="primary" disabled={busy} onclick={save}>{m.common_save()}</Button>
		{:else if canManage && now && saved !== null && !now.confirmed_at}
			<Button variant="danger" disabled={busy} onclick={confirm}>{m.client_purge_confirm()}</Button>
		{/if}
	{/snippet}
</Modal>

<style>
	.fields,
	section {
		display: flex;
		flex-direction: column;
		gap: var(--sp-3);
	}
	section {
		gap: var(--sp-1);
	}
	.rows {
		list-style: none;
		margin: 0;
		padding: 0;
		max-height: 14rem;
		overflow-y: auto;
	}
	li {
		display: flex;
		flex-direction: column;
		padding: var(--sp-1) 0;
		border-bottom: 1px solid var(--border);
	}
	li:last-child {
		border-bottom: 0;
	}
	.top {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.when {
		margin-left: auto;
		flex: none;
	}
</style>
