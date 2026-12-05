<script lang="ts">
	import { Button, Link, Spinner, Text } from '@dorsk/tsumikit';
	import Pill from './Pill.svelte';
	import type { ContextItem } from '@bindings/ContextItem';
	import type { ContextItemSpec } from '@bindings/ContextItemSpec';
	import type { ContextMatch } from '@bindings/ContextMatch';
	import type { ContextRevision } from '@bindings/ContextRevision';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { ago, lineDiff, pendingChanges, toSpec } from './context.logic';

	let {
		item,
		revisions,
		loading,
		busy,
		dirty,
		summary,
		onrestore,
		onsettle
	}: {
		item: ContextItem;
		revisions: ContextRevision[];
		loading: boolean;
		busy: boolean;
		/** Unsaved edits in the pane: a restore would silently drop them. */
		dirty: boolean;
		summary: (m: ContextMatch) => string;
		onrestore: (rev: ContextRevision) => void;
		onsettle: (approve: boolean) => void;
	} = $props();

	const versions = $derived<ContextRevision[]>(
		revisions.length
			? revisions
			: [{ version: item.version, spec: toSpec(item), by_session: item.updated_by_session, created_at: item.updated_at }]
	);
	let picked = $state<'pending' | number | null>(null);
	$effect(() => {
		void item.version;
		picked = null;
	});
	const sel = $derived((picked === 'pending' && !item.pending ? null : picked) ?? (item.pending ? 'pending' : item.version));
	const view = $derived.by((): { cur: ContextItemSpec; prev: ContextItemSpec | null; head: string } => {
		if (sel === 'pending' && item.pending)
			return { cur: item.pending, prev: toSpec(item), head: m.context_page_rev_pending_against({ version: item.version }) };
		const at = versions.findIndex((r) => r.version === sel);
		const cur = versions[at] ?? versions[0];
		const prev = versions.slice(at + 1).find((r) => r.version < cur.version) ?? null;
		return {
			cur: cur.spec,
			prev: prev?.spec ?? null,
			head: prev
				? m.context_page_rev_against({ version: cur.version, previous: prev.version })
				: m.context_page_rev_first({ version: cur.version })
		};
	});
	const diff = $derived(
		view.prev ? lineDiff(view.prev.body, view.cur.body) : view.cur.body.split('\n').map((text) => ({ op: 'add' as const, text }))
	);
	const changes = $derived(view.prev ? pendingChanges(view.prev, view.cur, summary) : []);
	const restorable = $derived(typeof sel === 'number' && sel !== item.version ? versions.find((r) => r.version === sel) : undefined);
	const now = Date.now();
</script>

{#snippet author(by: string | null, name?: string)}
	{#if by}<Link href={sessionHref(by)}>{m.context_page_by_session({ session: by.slice(0, 8) })}</Link>{:else if name}{name}{:else}{m.context_page_by_you()}{/if}
{/snippet}

<div class="revs" data-revisions>
	<div class="list">
		{#if item.pending}
			<button type="button" class="rv" class:on={sel === 'pending'} data-rev="pending" onclick={() => (picked = 'pending')}>
				<span class="top"><b>{m.context_page_rev_proposed()}</b><Pill kind="warn" title={m.context_page_rev_awaiting()}>{m.context_page_rev_awaiting()}</Pill></span>
				<small>{@render author(item.updated_by_session)}</small>
			</button>
		{/if}
		{#if loading}<Spinner />{/if}
		{#each versions as r (r.version)}
			<button type="button" class="rv" class:on={sel === r.version} data-rev={r.version} onclick={() => (picked = r.version)}>
				<span class="top"
					><b>v{r.version}</b>{#if r.version === item.version}<Text as="span" size="xs" tone="faint">{m.context_page_rev_current()}</Text>{/if}</span
				>
				<small>{@render author(r.by_session, r.by_user_name)} · <time datetime={r.created_at} title={new Date(r.created_at).toLocaleString()}>{ago(r.created_at, now)}</time></small>
			</button>
		{/each}
	</div>
	<div class="view">
		<div class="bar">
			<Text size="sm" tone="muted">{view.head}</Text>
			<span class="sp"></span>
			{#if sel === 'pending'}
				<Button size="sm" variant="primary" disabled={busy} onclick={() => onsettle(true)}>{m.context_page_approve()}</Button>
				<Button size="sm" variant="ghost" hoverDanger disabled={busy} onclick={() => onsettle(false)}>{m.context_page_reject()}</Button>
			{:else if restorable}
				{@const rev = restorable}
				<Button
					size="sm"
					disabled={busy || dirty}
					title={dirty ? m.context_page_restore_dirty() : undefined}
					onclick={() => onrestore(rev)}>{m.context_page_restore({ version: rev.version })}</Button
				>
			{/if}
		</div>
		{#each changes as c (c.field)}
			<div class="change">
				<Text size="xs" weight="medium">{c.field}</Text>
				<span class="d-del">{c.before || '—'}</span>
				<span class="d-add">{c.after || '—'}</span>
			</div>
		{/each}
		<pre class="diff" data-diff>{#each diff as l, i (i)}<span class="d-{l.op}">{l.op === 'add' ? '+ ' : l.op === 'del' ? '- ' : '  '}{l.text}</span>{/each}</pre>
	</div>
</div>

<style>
	.revs {
		display: grid;
		grid-template-columns: 12rem minmax(0, 1fr);
		gap: var(--sp-3);
		flex: 1;
		min-height: 0;
	}
	.list {
		display: flex;
		flex-direction: column;
		gap: 2px;
		min-height: 0;
		overflow: auto;
	}
	.rv {
		all: unset;
		box-sizing: border-box;
		display: block;
		padding: var(--sp-1) var(--sp-2);
		border-radius: var(--r-sm);
		color: var(--text-muted);
		cursor: pointer;
	}
	.rv:hover {
		background: var(--bg-elevated-2);
	}
	.rv.on {
		background: var(--bg-elevated-2);
		color: var(--text);
		box-shadow: inset 2px 0 var(--accent);
	}
	.rv:focus-visible {
		outline: var(--focus-ring);
	}
	.top {
		display: flex;
		align-items: center;
		gap: var(--sp-1-5);
		min-width: 0;
	}
	.top b {
		font-variant-numeric: tabular-nums;
		color: var(--text);
	}
	small {
		display: block;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
		font-size: var(--fs-xs);
		color: var(--text-faint);
	}
	.view {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		min-width: 0;
		min-height: 0;
	}
	.bar {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: var(--sp-2);
	}
	.sp {
		flex: 1;
	}
	.change {
		display: grid;
		grid-template-columns: 5rem minmax(0, 1fr) minmax(0, 1fr);
		gap: var(--sp-2);
		font-size: var(--fs-xs);
		overflow-wrap: anywhere;
	}
	.diff {
		flex: 1;
		min-height: 8rem;
		margin: 0;
		padding: var(--sp-2) 0;
		overflow: auto;
		font-family: var(--font-mono);
		font-size: var(--fs-xs);
		line-height: 1.5;
		background: var(--bg);
		border: 1px solid var(--border);
		border-radius: var(--r-md);
	}
	.diff span {
		display: block;
		padding: 0 var(--sp-2);
		white-space: pre-wrap;
		overflow-wrap: anywhere;
	}
	.d-add {
		color: var(--ok);
		background: color-mix(in srgb, var(--ok) 12%, transparent);
	}
	.d-del {
		color: var(--danger);
		background: color-mix(in srgb, var(--danger) 12%, transparent);
	}
	.change .d-del {
		text-decoration: line-through;
		background: none;
	}
	.change .d-add {
		background: none;
	}
	@media (max-width: 63.999rem) {
		.revs {
			grid-template-columns: minmax(0, 1fr);
			grid-template-rows: 8rem minmax(0, 1fr);
		}
	}
</style>
