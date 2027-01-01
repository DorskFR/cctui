<script lang="ts">
	// Over every page: a call that runs on another device, with its microphone
	// open, and what ends it there.
	import type { VoiceCall } from '@bindings/VoiceCall';
	import { Button, Icon } from '@dorsk/tsumikit';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { ApiError } from '#lib/api.ts';
	import { isOnScreen, sessionsOnScreen } from '#lib/onScreen.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { browserLabel } from '#lib/push.ts';
	import { endpoints, qk, useVoiceCalls } from '#lib/queries/index.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { liveSession } from '#lib/voice/liveSession.svelte.ts';
	import { ws } from '#lib/ws.svelte.ts';

	let {
		raised
	}: {
		/** Something else stands at the same place. */
		raised: boolean;
	} = $props();

	const qc = useQueryClient();
	const known = useVoiceCalls(() => true, sessionsOnScreen);
	const here = $derived([liveSession.active, liveSession.voice.call][1]);
	const calls = $derived(
		(known.data ?? []).filter((c) => c.conversation !== here && (c.own || isOnScreen(c.session_id)))
	);
	let ending = $state.raw<string | null>(null);

	const ask = () => qc.invalidateQueries({ queryKey: qk.voiceCalls });
	// What changed while there was no connection was not told.
	$effect(() => {
		if (ws.status === 'open') void ask();
	});

	const clock = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
	const dated = new Intl.DateTimeFormat(undefined, {
		day: 'numeric',
		month: 'short',
		hour: '2-digit',
		minute: '2-digit',
		hourCycle: 'h23'
	});
	const since = (at: number) =>
		(new Date(at).toDateString() === new Date().toDateString() ? clock : dated).format(at);
	const line = ({ device, since: at }: VoiceCall) =>
		device ? m.voice_elsewhere({ device, time: since(at) }) : m.voice_elsewhere_unknown({ time: since(at) });

	async function end({ conversation }: VoiceCall) {
		ending = conversation;
		try {
			await endpoints.endVoiceCall({ conversation, device: browserLabel() });
		} catch (err) {
			if (!(err instanceof ApiError && err.status === 404)) toasts.error(m.voice_elsewhere_failed());
		}
		await ask();
		ending = null;
	}

	/** Conversations keep their end free of the lines. */
	const room = (n: number) => () => {
		const root = document.documentElement.style;
		root.setProperty('--voice-elsewhere-room', `calc(${n} * 44px + var(--sp-8))`);
		return () => root.removeProperty('--voice-elsewhere-room');
	};
</script>

{#if calls.length}
	<div class="elsewhere" class:raised role="status" data-journey="voice-elsewhere" {@attach room(calls.length)}>
		{#each calls as call (call.conversation)}
			<div class="call">
				<Icon name="mic" size={16} />
				<span class="line" title={line(call)}>{line(call)}</span>
				<Button
					size="sm"
					pill
					style="min-height: 44px; pointer-events: auto"
					disabled={ending === call.conversation}
					aria-label={m.voice_elsewhere_end({ device: call.device ?? '' })}
					onclick={() => void end(call)}
				>
					{m.voice_tile_end()}
				</Button>
			</div>
		{/each}
	</div>
{/if}

<style>
	.elsewhere {
		position: fixed;
		--clear: max(var(--bottom-chrome), var(--composer-row-clear, 0px));
		inset: auto var(--sp-3) calc(max(var(--clear), var(--transcript-foot, 0px)) + var(--sp-2));
		z-index: calc(var(--z-drawer) + 2);
		display: flex;
		flex-direction: column;
		align-items: center;
		gap: var(--sp-1);
		pointer-events: none;
	}
	.raised {
		/* The button that stops the reading. */
		--stop-h: 44px;
		bottom: calc(max(var(--clear) + 2 * var(--sp-8), var(--transcript-foot, 0px)) + var(--stop-h) + var(--sp-3));
	}
	.call {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		max-width: 100%;
		min-height: 44px;
		padding-inline-start: var(--sp-3);
		border-radius: var(--r-pill);
		background: var(--bg-elevated);
		box-shadow:
			0 0 0 1px var(--border),
			var(--shadow-lg);
		color: var(--text);
		font-size: var(--fs-sm);
	}
	.line {
		min-width: 0;
		overflow: hidden;
		text-overflow: ellipsis;
		white-space: nowrap;
	}
</style>
