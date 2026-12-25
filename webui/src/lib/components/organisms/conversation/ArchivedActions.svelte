<script lang="ts">
	// Composer stand-in for an archived session: read-only hint plus the ways to
	// go on from it. The rightmost one is the primary.
	import { Button, Text } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		onNewFromScript,
		onFork,
		onResume,
		onFollowup
	}: {
		onNewFromScript: () => void;
		/** Omitted → no Fork button. */
		onFork?: () => void;
		/** Omitted → no Resume button. */
		onResume?: () => void;
		/** Omitted → no Follow-up button. */
		onFollowup?: () => void;
	} = $props();
</script>

<div class="archived-actions">
	<div class="hint"><Text tone="muted" size="sm">{m.composer_archived_readonly()}</Text></div>
	<span class="archived-actions-btns">
		<Button variant={onFollowup || onResume ? 'default' : 'primary'} onclick={onNewFromScript}
			>{m.composer_new_from_script()}</Button
		>
		{#if onFork}<Button onclick={onFork}>{m.composer_fork()}</Button>{/if}
		{#if onResume}
			<Button variant={onFollowup ? 'default' : 'primary'} onclick={onResume}>{m.composer_resume()}</Button>
		{/if}
		{#if onFollowup}
			<Button variant="primary" onclick={onFollowup}>{m.composer_followup_send()}</Button>
		{/if}
	</span>
</div>

<style>
	.archived-actions {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		gap: var(--sp-2);
		padding: var(--sp-2) var(--sp-3);
	}
	/* Right-aligned action cluster. */
	.archived-actions-btns {
		display: flex;
		align-items: center;
		flex-wrap: wrap;
		justify-content: flex-end;
		gap: var(--sp-2);
		margin-left: auto;
	}
	.hint {
		text-align: center;
		width: 100%;
	}
</style>
