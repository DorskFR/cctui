<script lang="ts">
	import { Button, IconButton, Text } from '@dorsk/tsumikit';
	import { copyText } from '#lib/clipboard.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { isOpenableUrl } from './terminalLinks';

	let { url, ondismiss }: { url: string; ondismiss: () => void } = $props();

	const host = $derived(isOpenableUrl(url) ? new URL(url).host : '');
</script>

{#if host}
	<div class="signin" role="status" data-testid="signin-link-card">
		<div class="head">
			<Text size="sm" weight="semibold">{m.conversation_signin_title()}</Text>
			<Text tone="faint" size="xs" variant="code">{host}</Text>
			<span class="spacer"></span>
			<IconButton
				inline
				glyphSize={14}
				icon="x"
				label={m.conversation_signin_dismiss_aria()}
				onclick={ondismiss}
			/>
		</div>
		<div class="actions">
			<Button size="sm" variant="primary" href={url} target="_blank" rel="noopener noreferrer">
				{m.conversation_signin_open()}
			</Button>
			<Button size="sm" onclick={() => copyText(url, m.conversation_signin_copied())}>
				{m.common_copy()}
			</Button>
		</div>
		<Text as="p" tone="muted" size="xs">{m.conversation_signin_hint()}</Text>
	</div>
{/if}

<style>
	.signin {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		margin: var(--sp-2) var(--sp-3) 0;
		padding: var(--sp-2) var(--sp-3);
		border: 1px solid var(--border-strong);
		border-radius: var(--r-md);
		background: var(--bg-elevated-2);
		min-width: 0;
	}
	.head {
		display: flex;
		align-items: baseline;
		gap: var(--sp-2);
		min-width: 0;
	}
	.spacer {
		flex: 1;
	}
	.actions {
		display: flex;
		gap: var(--sp-2);
	}
</style>
