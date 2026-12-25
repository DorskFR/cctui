<script lang="ts">
	// No `tone` on the primary: it recolors the label over the accent fill
	// (unreadable), so the cold/imminent state lives in the label and the title.
	import { Button, SplitButton, type MenuItem } from '@dorsk/tsumikit';
	import { compact } from '#lib/format.ts';
	import type { EnterRoute } from '#lib/followup.ts';
	import { contextTokens } from './contextMeter';
	import { setArchiveWhenDone } from './archiveWhenDone';
	import { errMessage } from '#lib/api.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let {
		items,
		disabled,
		uploading,
		cacheCold,
		coldImminent,
		coldCountdownSecs,
		burstTokens,
		autoFollowupTokens = null,
		route = 'send',
		launching = false,
		menu = true,
		armed = true,
		archiveWhenDone = null,
		onclick
	}: {
		items: MenuItem[];
		disabled: boolean;
		uploading: boolean;
		cacheCold: boolean;
		coldImminent: boolean;
		coldCountdownSecs: number | null;
		burstTokens: number | null;
		/** Set when the server will follow a plain send up: the context in use. */
		autoFollowupTokens?: number | null;
		/** Where a click goes; anything but `send` labels the follow-up. */
		route?: EnterRoute;
		launching?: boolean;
		/** False when nothing could go in the caret menu: a plain button then. */
		menu?: boolean;
		/** False keeps Send quiet: an idle composer must not add a filled primary. */
		armed?: boolean;
		/** The session "Send and archive when done" arms; null leaves the entry out. */
		archiveWhenDone?: string | null;
		onclick: () => void;
	} = $props();

	// Armed before the send: the server only counts a reply that lands after
	// the arm, so a turn that ends before a later arm would never archive.
	async function sendAndArchive() {
		if (!archiveWhenDone) return;
		try {
			await setArchiveWhenDone(archiveWhenDone, true);
		} catch (e) {
			toasts.error(m.l1_archive_when_done_failed({ message: errMessage(e) }));
			return;
		}
		onclick();
	}
	const menuItems: MenuItem[] = $derived(
		archiveWhenDone
			? [
					...items,
					{
						id: 'send-archive-when-done',
						label: m.l1_send_archive_when_done(),
						icon: 'archive',
						onselect: () => void sendAndArchive()
					}
				]
			: items
	);

	const followup = $derived(cacheCold && route !== 'send');
	const auto = $derived(followup ? null : autoFollowupTokens);
	const coldTitle = $derived(
		burstTokens
			? m.composer_cache_cold_burst({ tokens: compact(burstTokens) })
			: m.composer_cache_cold()
	);
	const title = $derived(
		followup
			? route === 'launch'
				? m.composer_followup_auto_title()
				: m.composer_followup_modal_title()
			: auto !== null
				? m.autofollowup_send_title()
				: cacheCold
					? coldTitle
					: coldImminent
						? m.composer_cache_imminent()
						: undefined
	);
	const variant: 'primary' | 'ghost' = $derived(armed ? 'primary' : 'ghost');
	const verb = $derived(followup ? m.composer_followup_send() : m.composer_send());
</script>

{#snippet sendLabel()}
	{#if uploading}{m.composer_uploading()}{:else if launching}{m.composer_followup_launching()}{:else if auto !== null}{m.autofollowup_send(
			{ tokens: contextTokens(auto) }
		)}{:else if coldImminent}{m.composer_send()} (<span
			class="countdown">{coldCountdownSecs}s</span
		>){:else if cacheCold && burstTokens}{verb} ❄️ ~{compact(burstTokens)}{:else if cacheCold}{verb}
		❄️{:else}{m.composer_send()}{/if}
{/snippet}

{#if menu || archiveWhenDone}
	<SplitButton
		{variant}
		size="sm"
		caret="half"
		label={m.composer_schedule_menu()}
		items={menuItems}
		placement="top-end"
		disabled={disabled || launching}
		{onclick}
		{title}
	>
		{@render sendLabel()}
	</SplitButton>
{:else}
	<Button {variant} size="sm" disabled={disabled || launching} {onclick} {title}>
		{@render sendLabel()}
	</Button>
{/if}

<style>
	/* Fixed-width, tabular digits so "59s"→"0s" doesn't jitter the button. */
	.countdown {
		display: inline-block;
		min-width: 2.4ch;
		text-align: right;
		font-variant-numeric: tabular-nums;
	}
</style>
