<script lang="ts">
	import { updated } from '$app/state';
	import { ws } from '#lib/ws.svelte.ts';
	import { Icon, Text } from '@dorsk/tsumikit';
	import NavLink from '#lib/components/atoms/NavLink.svelte';
	import ProviderStatusAlert from '#lib/components/molecules/ProviderStatusAlert.svelte';
	import { liveSession } from '#lib/voice/liveSession.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	// A page load would end a running live voice.
	const waits = $derived(updated.current && !liveSession.active);
	let version = $state<string | null>(null);
	const label = $derived(
		!waits
			? m.nav_sessions()
			: version
				? m.reload_new_version({ version })
				: m.reload_new_version_unnamed()
	);

	$effect(() => {
		if (!updated.current) return;
		fetch('/_app/version.json', { cache: 'no-store' })
			.then((r) => r.json())
			.then((built: { version: string }) => (version = built.version.split('+')[0] || null))
			.catch(() => {});
	});

	function tap(e: MouseEvent) {
		if (!waits || e.metaKey || e.ctrlKey || e.shiftKey) return;
		e.preventDefault();
		location.reload();
	}
</script>

<div class="lead">
	<NavLink href="/sessions" title={label} aria-label={waits ? label : undefined} onclick={tap}>
		<div class="brand">
			<span class="mark">
				<Text variant="code" tone="accent" size="lg" weight="bold">»_</Text>
				{#if waits}<span class="new" data-testid="new-version"><Icon name="arrow-up" size={11} strokeWidth={3} /></span>{/if}
			</span>
			<Text size="lg" weight="bold">cctui</Text>
		</div>
	</NavLink>
	<span
		class="conn"
		class:on={ws.status === 'open'}
		class:mid={ws.status === 'connecting'}
		title={m.nav_ws_status({ status: ws.status })}
	></span>
	<ProviderStatusAlert />
</div>

<style>
	.lead {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.brand {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.conn {
		width: 8px;
		height: 8px;
		border-radius: 50%;
		background: var(--dot-dead);
		flex: none;
	}
	.conn.on {
		background: var(--ok);
		box-shadow: 0 0 6px var(--ok);
	}
	.conn.mid {
		background: var(--warn);
	}
	@media (pointer: coarse) {
		.brand {
			min-height: 44px;
		}
	}
	.mark {
		position: relative;
		display: inline-flex;
	}
	.new {
		position: absolute;
		inset-block-start: calc(-1 * var(--sp-1));
		inset-inline-end: calc(-1 * var(--sp-2));
		display: grid;
		place-items: center;
		width: 15px;
		height: 15px;
		border-radius: 50%;
		background: var(--accent);
		color: var(--text-on-accent);
		box-shadow: 0 0 0 2px var(--bg-elevated);
		pointer-events: none;
	}
</style>
