<script lang="ts">
	// Formats the text selected in the message field.
	import { IconButton } from '@dorsk/tsumikit';
	import SelectionBar from '#lib/components/molecules/SelectionBar.svelte';
	import { formatsAt, type Format } from '#lib/formatText.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { isMac } from '#lib/platform.ts';
	import { dockRect, textareaSelectionRect, touchFirst } from './selectionRect';

	let {
		el,
		value,
		onformat
	}: {
		el: HTMLTextAreaElement | null | undefined;
		value: string;
		onformat: (kind: Format) => void;
	} = $props();

	const touch = touchFirst();
	const mod = isMac() ? '⌘' : 'Ctrl+';
	const shift = isMac() ? '⇧' : 'Shift+';
	const items = $derived<{ kind: Format; label: string; keys?: string; path: string }[]>([
		{ kind: 'bold', label: m.format_bold(), keys: `${mod}B`, path: 'M6 12h9a4 4 0 0 1 0 8H7a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1h7a4 4 0 0 1 0 8' },
		{ kind: 'italic', label: m.format_italic(), keys: `${mod}I`, path: 'M19 4h-9M14 20H5M15 4 9 20' },
		{ kind: 'strike', label: m.format_strike(), keys: isMac() ? `${shift}${mod}X` : `${mod}${shift}X`, path: 'M16 4H9a3 3 0 0 0-2.83 4M14 12a4 4 0 0 1 0 8H6M4 12h16' },
		{ kind: 'code', label: m.format_code(), path: 'm16 18 6-6-6-6M8 6l-6 6 6 6' },
		{ kind: 'quote', label: m.format_quote(), keys: `${mod}/`, path: 'M17 5H3M21 12H8M21 19H8M3 12v7' },
		{ kind: 'bullets', label: m.format_bullets(), path: 'M3 5h.01M3 12h.01M3 19h.01M8 5h13M8 12h13M8 19h13' },
		{ kind: 'numbers', label: m.format_numbers(), path: 'M11 5h10M11 12h10M11 19h10M4 4h1v5M4 9h2M6.5 20H3.4c0-1 2.6-1.925 2.6-3.5a1.5 1.5 0 0 0-2.6-1.02' }
	]);

	let bar = $state<SelectionBar>();
	let span = $state<[number, number]>([0, 0]);
	const lit = $derived(formatsAt(value, span[0], span[1]));
	let pressed = false;
	let timer: ReturnType<typeof setTimeout> | undefined;

	function rect(): DOMRect | null {
		if (!el || document.activeElement !== el || el.selectionStart === el.selectionEnd) return null;
		if (!el.value.slice(el.selectionStart, el.selectionEnd).trim()) return null;
		return touch ? dockRect(el, { field: true }) : textareaSelectionRect(el);
	}
	function settle() {
		clearTimeout(timer);
		if (el) span = [el.selectionStart, el.selectionEnd];
		if (pressed) return bar?.hide();
		timer = setTimeout(() => bar?.show(), touch ? 250 : 80);
	}

	$effect(() => {
		const field = el;
		if (!field) return;
		// Firefox and Safari report the selection of a field in different places.
		const events = ['select', 'selectionchange', 'keyup', 'blur', 'input'] as const;
		for (const ev of events) field.addEventListener(ev, settle);
		const down = (e: PointerEvent) => (pressed = e.pointerType !== 'touch');
		field.addEventListener('pointerdown', down);
		return () => {
			for (const ev of events) field.removeEventListener(ev, settle);
			field.removeEventListener('pointerdown', down);
			clearTimeout(timer);
			bar?.hide();
		};
	});
</script>

<svelte:document
	onselectionchange={() => {
		if (el && document.activeElement === el) settle();
	}}
	onpointerup={() => {
		if (!pressed) return;
		pressed = false;
		settle();
	}}
	onpointercancel={() => (pressed = false)}
/>

<SelectionBar bind:this={bar} label={m.format_selection_composer()} {rect}>
	{#each items as it (it.kind)}
		<IconButton
			box={touch ? 'md' : 'sm'}
			size={touch ? 18 : 16}
			label={it.label}
			title={it.keys ? `${it.label} (${it.keys})` : it.label}
			pressed={lit.has(it.kind)}
			data-format={it.kind}
			onclick={() => onformat(it.kind)}
		>
			<path d={it.path} />
		</IconButton>
	{/each}
</SelectionBar>
