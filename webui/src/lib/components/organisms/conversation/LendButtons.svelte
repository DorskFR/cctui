<script lang="ts">
	import type { PluginInfo } from '@bindings/PluginInfo';
	import type { SessionListItem } from '@bindings/SessionListItem';
	import { IconButton } from '@dorsk/tsumikit';
	import { errMessage } from '#lib/api.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { type LendHere, lendHere, useLendActions, useLending } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';

	let { session, apps }: { session: SessionListItem; apps: readonly PluginInfo[] } = $props();

	const lending = useLending(() => apps.length > 0);
	const actions = useLendActions();
	const buttons = $derived(
		apps
			.map((app) => ({ app, here: lendHere(lending.data, app.id, session) }))
			.filter((b) => b.here !== 'absent')
	);
	let busy = $state<string | null>(null);

	const label = (name: string, here: LendHere) =>
		here === 'mine' ? m.lend_take_back({ name }) : here === 'elsewhere' ? m.lend_move_here({ name }) : m.lend_app({ name });

	async function toggle(app: PluginInfo, here: LendHere) {
		busy = app.id;
		try {
			await (here === 'mine' ? actions.takeBack(session.id, app.id) : actions.lend(session.id, app.id));
		} catch (e) {
			toasts.error(m.lend_failed({ name: app.name, message: errMessage(e) }));
		} finally {
			busy = null;
		}
	}
</script>

{#each buttons as { app, here } (app.id)}
	<IconButton
		box="md"
		size={20}
		variant="ghost"
		pressed={here === 'mine'}
		disabled={busy === app.id}
		label={label(app.name, here)}
		title={label(app.name, here)}
		data-journey="lend"
		data-app={app.id}
		data-lend={here}
		style={here === 'mine' ? '--accent: var(--warn); color: var(--warn)' : undefined}
		onclick={() => toggle(app, here)}
	>
		{#each app.lend?.picture ?? [] as d (d)}
			<path {d} />
		{/each}
	</IconButton>
{/each}
