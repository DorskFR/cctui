<script lang="ts">
	import { beforeNavigate, goto } from '$app/navigation';
	import { Button, ConfirmModal, Text } from '@dorsk/tsumikit';
	import { pinnedBarClearance } from '#lib/composerClearance.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { guardVerdict, resumeOf, type Resume } from './unsaved-guard';

	let {
		dirty,
		changes,
		saving = false,
		invalid = false,
		onsave,
		ondiscard,
		stays
	}: {
		dirty: boolean;
		changes?: number;
		saving?: boolean;
		invalid?: boolean;
		onsave: () => unknown;
		ondiscard: () => void;
		/** Navigations the editor survives (its own tab changes) pass unprompted. */
		stays?: (to: URL) => boolean;
	} = $props();

	let pending = $state<Resume | null>(null);
	let leaving = false;

	beforeNavigate((nav) => {
		if (leaving) return;
		const attempt = {
			type: nav.type,
			to: nav.to?.url ?? null,
			willUnload: nav.willUnload,
			delta: nav.type === 'popstate' ? nav.delta : undefined
		};
		const verdict = guardVerdict(dirty, attempt, stays);
		if (verdict === 'pass') return;
		nav.cancel();
		if (verdict === 'ask') pending = resumeOf(attempt, location.origin);
	});

	async function leave() {
		const to = pending;
		pending = null;
		if (!to) return;
		leaving = true;
		if (to.kind === 'history') return history.go(to.delta);
		if (to.kind === 'assign') return location.assign(to.url);
		await goto(to.url).finally(() => (leaving = false));
	}
</script>

{#if dirty}
	<div class="bar" role="region" aria-label={m.account_page_unsaved()} data-journey="save-bar" {@attach pinnedBarClearance}>
		<Text as="span" size="sm" tone="muted">
			{changes ? m.account_page_unsaved_n({ n: changes }) : m.account_page_unsaved()}
		</Text>
		<span class="spacer"></span>
		<Button size="sm" disabled={saving} onclick={ondiscard}>{m.account_page_discard()}</Button>
		<Button size="sm" variant="primary" disabled={invalid || saving} loading={saving} onclick={onsave}>
			{m.common_save()}
		</Button>
	</div>
{/if}

<ConfirmModal
	open={pending !== null}
	tone="danger"
	title={m.account_page_unsaved_title()}
	message={m.account_page_unsaved_message()}
	confirmLabel={m.account_page_unsaved_leave()}
	cancelLabel={m.account_page_unsaved_stay()}
	onconfirm={leave}
	oncancel={() => (pending = null)}
/>

<style>
	.bar {
		position: sticky;
		bottom: var(--bottom-chrome);
		z-index: 5;
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
		border: 1px solid var(--border);
		border-radius: var(--r-lg);
		background: var(--bg-elevated);
		box-shadow: var(--shadow-md);
	}
	.spacer {
		flex: 1;
	}
</style>
