<script lang="ts">
	// Runs the app's live voice: what it needs from settings and the server, what
	// it tells a native shell, and the bubble while its session is off screen.
	import { untrack } from 'svelte';
	import { auth } from '#lib/auth.svelte.ts';
	import { locale } from '#lib/locale.svelte.ts';
	import { notify } from '#lib/notify.svelte.ts';
	import { useVoiceConfig } from '#lib/queries/index.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import { LIVE_COMMAND_EVENT, liveSession } from '#lib/voice/liveSession.svelte.ts';
	import LiveVoiceBubble from './LiveVoiceBubble.svelte';
	import LiveVoiceModalMute from './LiveVoiceModalMute.svelte';

	let {
		signedIn,
		dockRight = null
	}: {
		signedIn: boolean;
		/** Width of the panel docked on the right edge, if any. */
		dockRight?: string | null;
	} = $props();

	const voice = liveSession.voice;
	const config = useVoiceConfig(() => signedIn);

	$effect(() => {
		if (config.data) liveSession.format = config.data.tts_format ?? 'opus';
	});
	// Only an answer that says so means there is no live voice: none yet, or a
	// failed one, does not.
	$effect(() => {
		if (config.data && !voiceCaps(config.data).live) untrack(() => liveSession.end());
	});
	$effect(() => {
		if (voice.error) toasts.error(voice.error);
	});
	$effect(() => {
		voice.setLanguage(settings.voice.language);
	});
	$effect(() => {
		const { mode } = settings.voice;
		if (mode !== 'mic') voice.setWhisper(mode === 'whisper');
	});
	$effect(() => {
		const { multi } = settings.voice;
		untrack(() => voice.active && voice.setMulti(multi));
	});
	$effect(() => auth.onSignOut(() => liveSession.end()));

	$effect(() => {
		const state = liveSession.state;
		untrack(() => liveSession.publish(state));
	});
	$effect(() => {
		const command = (e: Event) => liveSession.command((e as CustomEvent).detail?.command);
		const retry = () => voice.reconnect(true);
		const seen = () => {
			if (document.visibilityState === 'visible') retry();
		};
		window.addEventListener(LIVE_COMMAND_EVENT, command);
		window.addEventListener('online', retry);
		document.addEventListener('visibilitychange', seen);
		return () => {
			window.removeEventListener(LIVE_COMMAND_EVENT, command);
			window.removeEventListener('online', retry);
			document.removeEventListener('visibilitychange', seen);
		};
	});

	const away = $derived(
		liveSession.active && !!liveSession.sessionId && !notify.openSessionIds.has(liveSession.sessionId)
	);
	/** The one session on screen, to speak with instead. */
	const here = $derived.by(() => {
		const [id, more] = [...notify.openSessionIds];
		return liveSession.voice.several && id && !more ? id : null;
	});
</script>

{#if liveSession.active}
	{#key locale.current}
		<LiveVoiceModalMute {voice} />
	{/key}
{/if}
{#if away}
	{#key locale.current}
		<LiveVoiceBubble session={liveSession} {here} {dockRight} />
	{/key}
{/if}
