<script lang="ts">
	import { Link, Text } from '@dorsk/tsumikit';
	import { useSessions } from '#lib/queries/index.ts';
	import { nameOf } from '#lib/sessionName.ts';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { m } from '#lib/paraglide/messages.js';

	let { by }: { by: string } = $props();

	const sessions = useSessions(() => false);
	const starter = $derived(sessions.data?.sessions.find((s) => s.id === by));
	const name = $derived((starter && (nameOf(starter) || starter.working_dir)) || by.slice(0, 8));
</script>

<span class="origin" data-testid="started-by">
	<Text size="xs" tone="muted" truncate>
		<Link href={sessionHref(by)} tone="muted">{m.session_started_by({ name })}</Link>
	</Text>
</span>

<style>
	.origin {
		display: inline-flex;
		flex: 0 2 auto;
		min-width: 0;
		overflow: hidden;
	}
</style>
