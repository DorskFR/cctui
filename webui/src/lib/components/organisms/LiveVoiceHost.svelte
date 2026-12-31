<script lang="ts">
	// Runs the app's live voice: what it needs from settings and the server, what
	// it tells a native shell, and the bubbles of the sessions one talks with.
	import { untrack } from 'svelte';
	import { useQueryClient } from '@tanstack/svelte-query';
	import { goto } from '$app/navigation';
	import { ApiError } from '#lib/api.ts';
	import { auth } from '#lib/auth.svelte.ts';
	import { addToMessage, composerKey } from '#lib/drafts.ts';
	import { serverDrafts } from '#lib/serverDrafts.ts';
	import { ws } from '#lib/ws.svelte.ts';
	import { locale } from '#lib/locale.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { isOnScreen } from '#lib/onScreen.svelte.ts';
	import { browserLabel } from '#lib/push.ts';
	import { endpoints, qk, useVoiceConfig } from '#lib/queries/index.ts';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { voiceCaps } from '#lib/voice/capabilities.ts';
	import { echo } from '#lib/voice/echo.svelte.ts';
	import { callRuns } from '#lib/voice/inCall.ts';
	import { LIVE_COMMAND_EVENT, liveSession } from '#lib/voice/liveSession.svelte.ts';
	import { soundsAloud, stopAloud } from '#lib/voice/playback.ts';
	import { sessionVoices } from '#lib/voice/sessionVoices.svelte.ts';
	import LiveVoiceModalMute from './LiveVoiceModalMute.svelte';
	import VoiceBubbles from './VoiceBubbles.svelte';
	import VoiceElsewhere from './VoiceElsewhere.svelte';
	import VoiceNameSheet from './VoiceNameSheet.svelte';
	import VoiceStop from './VoiceStop.svelte';
	import VoiceSubtitles from './VoiceSubtitles.svelte';

	let { signedIn }: { signedIn: boolean } = $props();

	const voice = liveSession.voice;
	const qc = useQueryClient();
	const config = useVoiceConfig(() => signedIn);

	$effect(() => {
		if (!config.data) return;
		liveSession.format = config.data.tts_format ?? 'opus';
		liveSession.model = config.data.stt_model;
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
		callRuns(voice.active);
		return () => callRuns(false);
	});
	$effect(() => {
		voice.setLanguage(settings.voice.language);
	});
	$effect(() => {
		const { mode } = settings.voice;
		if (mode !== 'mic') voice.setWhisper(mode === 'whisper');
	});
	/** Every field: a new name or voice counts, the same settings read again do not. */
	const calls = $derived(JSON.stringify(settings.voice.sessions));
	$effect(() => {
		void calls;
		untrack(() => voice.active && voice.syncSessions());
	});
	$effect(() => {
		if (!config.data || !settings.voice.speeds) return;
		const voice = settings.voice.voice || config.data.tts_voice || '';
		untrack(() => settings.settleSpeeds(voice));
	});
	$effect(() => {
		void [settings.voice.voice, settings.voice.muteCue];
		for (const id of [liveSession.sessionId, ...settings.voice.sessions.map((s) => s.id)]) if (id) sessionVoices.own(id);
		untrack(() => voice.syncVoice());
	});
	const byVoice = $derived(JSON.stringify([settings.voice.voiceMute, settings.voice.stopWords]));
	$effect(() => {
		void byVoice;
		untrack(() => voice.syncCommands());
	});
	$effect(() => {
		void liveSession.speed;
		untrack(() => liveSession.paceChanged());
	});
	$effect(() => {
		void settings.voice.micId;
		return echo.watch();
	});
	const hears = $derived(voice.active && voice.mic === null);
	$effect(() => {
		if (hears) untrack(() => void echo.look());
	});
	$effect(() => {
		void [echo.on, settings.voice.micId];
		untrack(() => liveSession.micChanged());
	});
	let moved: ReturnType<typeof toasts.info> | null = null;
	// It would lie over the button that starts the next call.
	$effect(() => {
		if ((!voice.active && !liveSession.naming) || moved === null) return;
		toasts.dismiss(moved);
		moved = null;
	});
	// A message given up can arrive all the same: then its words are not to be
	// sent a second time.
	const givenUp = new Map<string, ReturnType<typeof toasts.error>>();
	$effect(() => {
		const offReturned = ws.onWordsReturned((id) => void serverDrafts.refresh(composerKey(id)));
		const offTaken = ws.onWordsTaken(({ session, words }) => {
			const told = givenUp.get(`${session} ${words}`);
			if (told !== undefined) toasts.dismiss(told);
			givenUp.delete(`${session} ${words}`);
			toasts.info(m.voice_arrived_late());
		});
		return () => {
			offReturned();
			offTaken();
		};
	});
	/** To end the voice of a session ends its call, whichever device holds it. */
	async function endElsewhere(id: string) {
		try {
			const { calls } = await endpoints.voiceCalls();
			const call = calls.find((c) => c.own && c.session_id === id && !(voice.active && c.conversation === voice.call));
			if (!call) return;
			await endpoints.endVoiceCall({ conversation: call.conversation, device: browserLabel() });
		} catch (err) {
			if (!(err instanceof ApiError && err.status === 404)) toasts.error(m.voice_elsewhere_failed());
		}
		await qc.invalidateQueries({ queryKey: qk.voiceCalls });
	}
	// Its words are in its conversation, as any voice note.
	$effect(() => {
		liveSession.onUnheard = (names, first) =>
			toasts.info(m.voice_unheard({ names: names.join(', ') }), 10_000, {
				label: m.voice_bubble_open(),
				run: () => void goto(sessionHref(first))
			});
		liveSession.onAway = (device, back) => {
			moved = toasts.info(device ? m.voice_moved({ device }) : m.voice_moved_unknown(), 0, {
				label: m.voice_moved_back(),
				run: back
			});
		};
		liveSession.onLeft = (id) => void endElsewhere(id);
		liveSession.onEndedFrom = (device) => {
			moved = toasts.info(device ? m.voice_ended_from({ device }) : m.voice_ended_from_unknown(), 0);
		};
		liveSession.onNotSent = () => toasts.error(m.voice_not_sent());
		liveSession.onUndelivered = (id, text) => {
			addToMessage(id, text);
			const told = toasts.error(m.voice_undelivered({ text }), 0, {
				label: m.voice_bubble_open(),
				run: () => void goto(sessionHref(id))
			});
			givenUp.set(`${id} ${text}`, told);
		};
		return () => {
			liveSession.onAway = null;
			liveSession.onLeft = null;
			liveSession.onEndedFrom = null;
			liveSession.onNotSent = null;
			liveSession.onUndelivered = null;
			liveSession.onUnheard = null;
		};
	});
	$effect(() => auth.onSignOut(() => liveSession.end()));
	$effect(() => auth.onForget(() => liveSession.forget()));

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

	/** Voice ended on another device takes its bubble away here too. */
	const SAME_ELSEWHERE_MS = 10_000;
	const anyBubble = $derived(settings.voice.sessions.length > 0);
	$effect(() => {
		if (!anyBubble) return;
		const look = setInterval(() => document.hidden || settings.resync(), SAME_ELSEWHERE_MS);
		return () => clearInterval(look);
	});

	const words = $derived(liveSession.talk.words);
	const addressee = $derived(
		words && !isOnScreen(words.session)
			? settings.voice.sessions.find((s) => s.id === words.session)?.name
			: undefined
	);
	const live = $derived(!!config.data && voiceCaps(config.data).live);
	const reading = $derived(soundsAloud() || voice.reading);
	function stopReading() {
		if (voice.reading) voice.stopReading();
		stopAloud();
	}
</script>

{#if liveSession.active || reading}
	{#key locale.current}
		<LiveVoiceModalMute {voice} {reading} onstop={stopReading} />
	{/key}
{/if}
{#if reading}
	{#key locale.current}
		<VoiceStop raised={live && !!words} onstop={stopReading} />
	{/key}
{/if}
{#if live}
	{#key locale.current}
		<VoiceElsewhere raised={reading || !!words} />
	{/key}
{/if}
{#if live && words}
	<VoiceSubtitles {words} to={addressee} />
{/if}
{#if live && liveSession.naming}
	{#key locale.current}
		<VoiceNameSheet session={liveSession} id={liveSession.naming.id} title={liveSession.naming.title} />
	{/key}
{/if}
{#if liveSession.active || (live && settings.voice.sessions.length)}
	{#key locale.current}
		<VoiceBubbles session={liveSession} />
	{/key}
{/if}
