<script lang="ts">
	// The sessions one talks with, as round bubbles over every page. Each keeps
	// the place it was dragged to on this device.
	import { Button, Icon, SettingRow, Switch } from '@dorsk/tsumikit';
	import { scale } from 'svelte/transition';
	import { goto } from '$app/navigation';
	import AccountBadge from '#lib/components/molecules/AccountBadge.svelte';
	import { m } from '#lib/paraglide/messages.js';
	import { sessionHref } from '#lib/sessionFailureToast.ts';
	import { sessionLabel } from '#lib/sessionLabel.ts';
	import { isOnScreen } from '#lib/onScreen.svelte.ts';
	import { settings, VOICE_COLORS, type VoiceCall } from '#lib/settings.svelte.ts';
	import { apart, BIN_PX, binAt, caught, dropped, freshPlace, LARGE_PX, type Place, position, SMALL_PX } from '#lib/voice/bubblePlace.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import type { LiveSession } from '#lib/voice/liveSession.svelte.ts';
	import { liveLabel } from './conversation/liveLabel';
	import VoiceBubbleEdit from './VoiceBubbleEdit.svelte';
	import VoiceSpeech from './VoiceSpeech.svelte';

	let { session }: { session: LiveSession } = $props();

	const KEY = 'cctui.voice-bubbles';
	const TAP_PX = 7;
	const HOLD_MS = 500;
	const BESIDE_PX = 14;
	const TILE = 'min-height: 44px; background: var(--bg-elevated-2); border-color: transparent';

	const voice = $derived(session.voice);
	const calls = $derived(settings.voice.sessions);
	const current = $derived(session.active ? session.sessionId : null);
	const talk = $derived(session.talk);

	let width = $state(0);
	let height = $state(0);
	const field = $derived({ width, height });
	let places = $state<Record<string, Place>>(stored());
	/** `over`: it sticks to the target that ends it. */
	let drag = $state<{ id: string; x: number; y: number; over: boolean } | null>(null);
	const bin = $derived(binAt(field));
	let menu = $state<string | null>(null);
	let speechHeight = $state(0);

	function stored(): Record<string, Place> {
		try {
			return JSON.parse(localStorage.getItem(KEY) ?? '{}');
		} catch {
			return {};
		}
	}
	function keep() {
		try {
			localStorage.setItem(KEY, JSON.stringify(places));
		} catch {
			/* private browsing: the places last until the page is left */
		}
	}

	const size = (id: string) => (id === current ? LARGE_PX : SMALL_PX);
	/** Where each wants to be, moved off the one last touched. */
	let first = $state('');
	const spots = $derived.by(() => {
		const wanted = Object.fromEntries(
			calls.map((c, i) => [c.id, { place: places[c.id] ?? freshPlace(i), size: size(c.id) }])
		);
		return apart(wanted, first in wanted ? first : (current ?? ''), field);
	});
	const at = (id: string) =>
		drag?.id === id ? { x: drag.x, y: drag.y } : position({ place: spots[id], size: size(id) }, field);

	// A renewed session has another id and the same bubble.
	let before: VoiceCall[] = [];
	$effect(() => {
		const now = calls;
		for (const c of now) {
			if (places[c.id]) continue;
			const old = before.find((b) => b.name === c.name && !now.some((n) => n.id === b.id));
			if (old && places[old.id]) {
				places[c.id] = places[old.id];
				keep();
			}
		}
		before = [...now];
	});

	let box: HTMLElement;
	let down: { id: string; x: number; y: number; dx: number; dy: number; held: boolean } | null = null;
	let hold: ReturnType<typeof setTimeout> | undefined;

	function press(e: PointerEvent, id: string) {
		if (e.button) return;
		dragged = false;
		const el = e.currentTarget as HTMLElement;
		const r = el.getBoundingClientRect();
		el.setPointerCapture(e.pointerId);
		down = { id, x: e.clientX, y: e.clientY, dx: e.clientX - r.x, dy: e.clientY - r.y, held: false };
		hold = setTimeout(() => {
			if (!down || drag) return;
			down.held = true;
			menu = id;
		}, HOLD_MS);
	}
	function move(e: PointerEvent) {
		if (!down) return;
		if (!drag && Math.hypot(e.clientX - down.x, e.clientY - down.y) < TAP_PX) return;
		clearTimeout(hold);
		menu = null;
		const f = box.getBoundingClientRect();
		const [x, y, s] = [e.clientX - f.x - down.dx, e.clientY - f.y - down.dy, size(down.id)];
		const over = caught(x, y, s, field);
		if (over && !drag?.over) navigator.vibrate?.(15);
		drag = { id: down.id, over, ...(over ? { x: bin.x - s / 2, y: bin.y - s / 2 } : { x, y }) };
	}
	function end(id: string) {
		const back = session.leave(id);
		toasts.info(m.voice_bubble_ended(), undefined, { label: m.toast_undo(), run: back });
	}
	function release(e: PointerEvent) {
		clearTimeout(hold);
		const was = down;
		down = null;
		if (drag) {
			const { id, over } = drag;
			const place = dropped(drag.x, drag.y, size(id), field);
			drag = null;
			dragged = true;
			if (over && e.type === 'pointerup') end(id);
			else put(id, place);
		} else if (was?.held) dragged = true;
	}
	/** The click that ends a drag or a long press is none. On a touch screen it
	 *  comes a while after the finger is lifted, or not at all. */
	let dragged = false;
	function click(e: MouseEvent, c: VoiceCall) {
		const ends = dragged && e.detail > 0;
		dragged = false;
		if (ends) return;
		byKey = !e.detail;
		if (talk.speech?.kind === 'ask') {
			const asked = talk.speech.sessions.includes(c.id);
			talk.close();
			if (asked) return voice.answer(c.id);
		}
		if (c.id === current) menu = menu === c.id ? null : c.id;
		else {
			menu = null;
			first = c.id;
			session.start(c.id, title(c));
		}
	}

	const info = (c: VoiceCall) => session.open.find((s) => s.id === c.id);
	const title = (c: VoiceCall) => {
		const s = info(c);
		return s ? sessionLabel(s) : c.name;
	};
	function label(c: VoiceCall) {
		const parts: string[] = [m.voice_bubble_name({ name: c.name, session: title(c) })];
		if (c.id === current) parts.push(m.voice_bubble_talking({ name: c.name }), liveLabel(voice));
		if (talk.queued.includes(c.id)) parts.push(m.voice_bubble_queued({ name: c.name }));
		else if (c.id !== current && talk.waiting.includes(c.id)) parts.push(m.voice_bubble_new({ name: c.name }));
		return parts.join('. ');
	}
	/** Nobody hears the user at the moment. */
	const deaf = $derived(
		voice.muted ||
			voice.mic === 'unavailable' ||
			voice.paused ||
			['connecting', 'reconnecting', 'warming'].includes(voice.status)
	);
	const speaking = (id: string) => talk.session === id && talk.speech?.kind === 'speaks';

	/** What is read aloud is in the conversation already where that is on screen. */
	const speech = $derived(
		talk.speech?.kind === 'speaks' && talk.session && isOnScreen(talk.session) ? null : talk.speech
	);
	/** The one whose words or menu show; only one at a time. */
	const beside = $derived(calls.find((c) => c.id === (menu ?? (drag ? drag.id : talk.session))));
	const shown = $derived(!!beside && (menu === beside.id || (talk.session === beside.id && !!speech)));
	const spot = $derived.by((): { style: string; from: 'left' | 'right'; tail: number } => {
		if (!beside) return { style: '', from: 'right', tail: 0 };
		const p = at(beside.id);
		const s = size(beside.id);
		const right = p.x + s / 2 > width / 2;
		const y = Math.max(0, Math.min(height - speechHeight, p.y + s / 2 - Math.min(speechHeight / 2, SMALL_PX / 2 + 8)));
		const room = (right ? p.x : width - p.x - s) - BESIDE_PX - 8;
		const style = `max-height:${height}px;max-width:${Math.max(120, Math.min(280, room))}px;top:${y}px;${right ? `right:${width - p.x + BESIDE_PX}px` : `left:${p.x + s + BESIDE_PX}px`};--from:${right ? '100%' : '0%'}`;
		return { style, from: right ? 'right' : 'left', tail: p.y + s / 2 - y };
	});

	/** What a bubble shows goes first; the page behind it stays. */
	function escape(e: KeyboardEvent) {
		if (e.key !== 'Escape' || document.querySelector('dialog[open]')) return;
		if (menu) {
			escaped = true;
			const back = box.querySelector<HTMLElement>(`[data-session="${menu}"] button`);
			menu = null;
			back?.focus();
		} else if (talk.speech?.kind === 'hold' || talk.speech?.kind === 'ask') cancel();
		else return;
		e.preventDefault();
		e.stopImmediatePropagation();
	}
	function cancel() {
		voice.cancelHold();
		talk.close();
	}
	const STEP = 0.08;
	/** Arrow keys move the bubble in focus. */
	function key(e: KeyboardEvent, id: string) {
		const place = spots[id];
		const to: Partial<Record<string, Place>> = {
			ArrowLeft: { ...place, side: 'left' },
			ArrowRight: { ...place, side: 'right' },
			ArrowUp: { ...place, y: Math.max(0, place.y - STEP) },
			ArrowDown: { ...place, y: Math.min(1, place.y + STEP) }
		};
		const next = to[e.key];
		if (!next) return;
		e.preventDefault();
		put(id, next);
	}
	function put(id: string, place: Place) {
		places[id] = place;
		first = id;
		const wanted = calls.map((c, i) => [c.id, { place: places[c.id] ?? freshPlace(i), size: size(c.id) }]);
		places = { ...places, ...apart(Object.fromEntries(wanted), id, field) };
		keep();
	}
	/** The menu was closed without keeping the name typed in it. */
	let escaped = false;
	/** A menu opened by key is entered. */
	const enter = (node: HTMLElement) => {
		escaped = false;
		if (byKey) (node.querySelector<HTMLElement>('[data-tiles] button') ?? node.querySelector('button'))?.focus();
	};
	let byKey = false;

	function outside(e: Event) {
		if (menu && !box.contains(e.target as Node)) menu = null;
	}
	/** The menu says whose it is, so it goes last. */
	function act(fn: () => void) {
		fn();
		menu = null;
	}
</script>

<svelte:window
	onpointerdown={outside}
	onkeydowncapture={escape}
/>

<div class="field" data-journey="voice-bubbles" bind:this={box} bind:clientWidth={width} bind:clientHeight={height}>
	{#if height}
		{#if drag}
			<div
				class="bin"
				class:over={drag.over}
				style="width:{BIN_PX}px;height:{BIN_PX}px;left:{bin.x - BIN_PX / 2}px;top:{bin.y - BIN_PX / 2}px"
				aria-hidden="true"
				transition:scale={{ duration: 150, start: 0.5 }}
			>
				<Icon name="x" size={28} style="margin: 0" />
			</div>
		{/if}
		{#each calls as c (c.id)}
			{@const p = at(c.id)}
			<div
				class="bubble"
				class:current={c.id === current}
				class:off={!session.active || (c.id === current && deaf)}
				class:lost={c.id === current && ['connecting', 'reconnecting', 'warming'].includes(voice.status)}
				class:drag={drag?.id === c.id}
				class:caught={drag?.id === c.id && drag.over}
				class:speaking={speaking(c.id)}
				class:busy={info(c)?.bucket === 'working' && !speaking(c.id)}
				style="--call:{VOICE_COLORS[c.color]};width:{size(c.id)}px;height:{size(c.id)}px;transform:translate({p.x}px,{p.y}px)"
				data-session={c.id}
				data-status={c.id === current ? voice.status : 'off'}
			>
				<span class="face"></span>
				<Button
					variant="ghost"
					pill
					style="position: absolute; inset: 0; width: 100%; height: 100%; padding: 0; border: 0; background: none; box-shadow: none; color: inherit; font: inherit; touch-action: none; user-select: none; -webkit-user-select: none; -webkit-touch-callout: none; cursor: inherit"
					aria-label={label(c)}
					aria-pressed={c.id === current}
					aria-expanded={menu === c.id}
					oncontextmenu={(e: MouseEvent) => {
						e.preventDefault();
						byKey = !e.detail && !down;
						menu = c.id;
					}}
					onpointerdown={(e: PointerEvent) => press(e, c.id)}
					onpointermove={move}
					onpointerup={release}
					onpointercancel={release}
					onclick={(e: MouseEvent) => click(e, c)}
					onkeydown={(e: KeyboardEvent) => key(e, c.id)}
				>
					<span class="mark">
						{#if c.id === current && voice.muted}
							<Icon name="mic-off" size={26} style="margin: 0; vertical-align: 0" />
						{:else}
							<span class="letter">{c.name[0].toUpperCase()}</span>
						{/if}
					</span>
				</Button>
				{#if info(c)?.account_name}
					<span class="account"><AccountBadge name={info(c)?.account_name} /></span>
				{/if}
				{#if talk.queued.includes(c.id) || (talk.waiting.includes(c.id) && c.id !== current)}<span class="new"></span>{/if}
			</div>
			{#if beside?.id === c.id && shown}
				<div
					class="speech"
					class:menu={!!menu}
					style={spot.style}
					role={menu ? 'group' : 'status'}
					aria-live={menu ? undefined : 'off'}
					aria-label={beside.name}
					bind:clientHeight={speechHeight}
					{@attach enter}
				>
					{#if menu}
						<VoiceBubbleEdit
							call={beside}
							title={title(beside)}
							account={info(beside)?.account_name}
							dropped={() => escaped}
						/>
						{#if beside.id === current && voice.several}
							<SettingRow label={m.voice_bubble_others()}>
								<Switch
									label={m.voice_bubble_others()}
									checked={voice.othersSpeak}
									onclick={() => voice.setOthersSpeak(!voice.othersSpeak)}
								/>
							</SettingRow>
						{/if}
						<div class="tiles" data-tiles>
							{#if beside.id === current}
								{@const mute = voice.muted ? m.voice_live_unmute() : m.voice_live_mute()}
								<Button
									variant="ghost"
									layout="stacked"
									glyph={voice.muted ? 'mic' : 'mic-off'}
									style={TILE}
									aria-label={mute}
									title={mute}
									onclick={() => act(() => voice.toggleMute())}
								>
									{voice.muted ? m.voice_tile_unmute() : m.voice_tile_mute()}
								</Button>
							{/if}
							<Button
								variant="ghost"
								layout="stacked"
								glyph="arrow-right"
								style={TILE}
								aria-label={m.voice_bubble_open()}
								title={m.voice_bubble_open()}
								onclick={() => act(() => void goto(sessionHref(beside.id)))}
							>
								{m.voice_tile_open()}
							</Button>
							<Button
								variant="ghost"
								layout="stacked"
								glyph="x"
								tone="danger"
								style={TILE}
								aria-label={m.voice_bubble_end()}
								title={m.voice_bubble_end()}
								onclick={() => act(() => session.leave(beside.id))}
							>
								{m.voice_tile_end()}
							</Button>
						</div>
					{:else if speech}
						<VoiceSpeech
							{speech}
							name={beside.name}
							{calls}
							{current}
							color={VOICE_COLORS[beside.color]}
							from={spot.from}
							tail={spot.tail}
							oncancel={cancel}
							onanswer={(id) => {
								voice.answer(id);
								talk.close();
							}}
						/>
					{/if}
				</div>
			{/if}
		{/each}
	{/if}
</div>

<style>
	/* Leaves out the header, the composer and the navigation. */
	.field {
		position: fixed;
		inset: calc(var(--header-h) + var(--safe-top, 0px) + var(--sp-2)) var(--safe-right, 0px)
			calc(max(var(--bottom-chrome), var(--composer-row-clear, 0px)) + var(--sp-2)) var(--safe-left, 0px);
		z-index: calc(var(--z-drawer) + 1);
		pointer-events: none;
	}
	.bubble {
		position: absolute;
		inset: 0 auto auto 0;
		z-index: 1;
		color: var(--bg);
		font-size: 1.25rem;
		font-weight: 800;
		cursor: grab;
		pointer-events: auto;
		transition: transform 0.3s cubic-bezier(0.2, 1.2, 0.4, 1);
	}
	.bubble.current {
		z-index: 2;
		font-size: 1.7rem;
	}
	.bubble.drag {
		z-index: 3;
		cursor: grabbing;
		transition: none;
	}
	.bubble.caught {
		transition: transform 0.12s ease-out;
	}
	.bin {
		position: absolute;
		z-index: 4;
		display: grid;
		place-items: center;
		border: 2px solid var(--danger);
		border-radius: 50%;
		background: color-mix(in srgb, var(--bg) 80%, transparent);
		color: var(--danger);
		box-shadow: var(--shadow-lg);
	}
	/* Grows into a ring around the bubble it holds, its X still on top. */
	.bin::before {
		content: '';
		position: absolute;
		inset: calc(-1 * var(--sp-0-5));
		border: 2px solid var(--danger);
		border-radius: 50%;
		transition: transform 0.15s ease-out;
	}
	.bin.over {
		background: color-mix(in srgb, var(--danger) 85%, transparent);
		color: var(--bg);
	}
	.bin.over::before {
		transform: scale(1.4);
	}
	.face {
		position: absolute;
		inset: 0;
		border-radius: 50%;
		background: var(--call);
		box-shadow:
			0 0 0 1px var(--border),
			var(--shadow-lg);
	}
	.current .face {
		box-shadow:
			0 0 0 3px var(--bg),
			0 0 0 6px var(--call),
			var(--shadow-lg);
	}
	.bubble:not(.current) .face {
		filter: saturate(0.8) brightness(0.88);
	}
	.off .face {
		opacity: 0.75;
	}
	.speaking .face::after,
	.lost .face::after,
	.busy .face::after {
		content: '';
		position: absolute;
		inset: calc(-1 * var(--sp-1));
		border-radius: 50%;
		border: 2px solid transparent;
	}
	.speaking .face::after {
		border-color: var(--call);
		animation: ring 1.1s infinite;
	}
	.lost .face::after,
	.busy .face::after {
		border-top-color: var(--call);
		animation: turn 1.2s linear infinite;
	}
	@keyframes ring {
		to {
			opacity: 0;
			transform: scale(1.3);
		}
	}
	@keyframes turn {
		to {
			transform: rotate(1turn);
		}
	}
	/* Fills the button, whose own label is a line of text with a gap after an icon. */
	.mark {
		position: absolute;
		inset: 0;
		display: grid;
		place-items: center;
	}
	.letter {
		line-height: 1;
		text-box: trim-both cap alphabetic;
	}
	.account {
		position: absolute;
		right: calc(-1 * var(--sp-1));
		bottom: calc(-1 * var(--sp-1));
		display: grid;
		place-items: center;
		font-size: 0;
		line-height: 0;
		min-width: 22px;
		height: 22px;
		border-radius: 50%;
		background: var(--bg-elevated-2);
		box-shadow: 0 0 0 1px var(--border);
		pointer-events: none;
	}
	.new {
		position: absolute;
		top: calc(-1 * var(--sp-0-5));
		right: calc(-1 * var(--sp-0-5));
		width: 16px;
		height: 16px;
		border-radius: 50%;
		border: 2px solid var(--bg);
		background: var(--danger);
	}
	.speech {
		position: absolute;
		z-index: 2;
		display: flex;
		flex-direction: column;
		width: max-content;
		color: var(--text);
		pointer-events: auto;
		transform-origin: var(--from) 40%;
		animation: pop 0.2s ease-out;
	}
	.menu {
		width: 17rem;
		padding: var(--sp-1);
		overflow: hidden auto;
		border: var(--edge-width) solid var(--overlay-edge);
		border-radius: var(--r-lg);
		background: var(--overlay-fill);
		box-shadow: var(--overlay-shadow);
	}
	.tiles {
		display: grid;
		grid-auto-columns: 1fr;
		grid-auto-flow: column;
		gap: var(--sp-1);
		padding: var(--sp-2) var(--sp-1) var(--sp-1);
	}
	@keyframes pop {
		from {
			opacity: 0;
			transform: scale(0.8);
		}
	}
	@media (prefers-reduced-motion: reduce) {
		.bubble,
		.bubble.caught,
		.bin::before {
			transition: none;
		}
		.speech,
		.speaking .face::after,
		.lost .face::after,
		.busy .face::after {
			animation: none;
		}
	}
</style>
