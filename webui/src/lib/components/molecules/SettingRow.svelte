<script lang="ts">
	// One setting (DESIGN.md › Settings rows): label and muted help on the left,
	// the control in a fixed-width column on the right (stacked on narrow
	// screens). The help is never cut: it stands there whole. The ⓘ is for
	// `info`, which says more; its text stays in the DOM, so the
	// `data-setting-row` filter matches it.
	import { untrack, type Snippet } from 'svelte';
	import { Badge, setFieldContext, Text, Tooltip } from '@dorsk/tsumikit';
	import { m } from '#lib/paraglide/messages.js';

	let {
		label,
		help,
		info,
		server = false,
		admin = false,
		wide = false,
		inline = false,
		disabled = false,
		selfLabelled = false,
		children,
		helpSlot,
		journey,
		journeyKey
	}: {
		label: string;
		help?: string;
		/** Longer explanation, behind the ⓘ next to the label. */
		info?: string;
		server?: boolean;
		admin?: boolean;
		wide?: boolean;
		/** Keep the control beside the label on narrow screens too (a short
		 *  button that opens a sheet). */
		inline?: boolean;
		disabled?: boolean;
		/** The row's control(s) name themselves (a segmented group, or several
		 *  controls sharing the row), so the row label owns no `for`. */
		selfLabelled?: boolean;
		children?: Snippet;
		/** Rich help (links, kbd) — used instead of `help` when given. */
		helpSlot?: Snippet;
		/** Guide anchor name, so a tour can point at this row. */
		journey?: string;
		journeyKey?: string;
	} = $props();

	const uid = $props.id();
	if (!untrack(() => selfLabelled)) setFieldContext({ id: uid, invalid: false });

</script>

{#snippet lblLine()}
	<span class="lbl-line">
		{label}
		{#if server || admin}
			<span class="pills">
				{#if server}<Badge tone="info" size="sm" uppercase border>{m.settings_scope_server()}</Badge>{/if}
				{#if admin}<Badge tone="warn" size="sm" uppercase border>{m.settings_scope_admin()}</Badge>{/if}
			</span>
		{/if}
	</span>
{/snippet}

<div
	class="row"
	class:wide
	class:inline
	class:disabled
	data-setting-row
	data-journey={journey}
	data-journey-key={journeyKey}
>
	<div class="lbl">
		<span class="head">
			{#if selfLabelled}
				<Text weight="semibold" as="div">{@render lblLine()}</Text>
			{:else}
				<label for={uid}><Text weight="semibold" as="span">{@render lblLine()}</Text></label>
			{/if}
			{#if info}
				<Tooltip text={info} inline maxWidth="22rem">
					{#snippet trigger()}
						<button type="button" class="info" aria-label={m.settings_row_more_info()}>ⓘ</button>
					{/snippet}
				</Tooltip>
			{/if}
		</span>
		{#if helpSlot}
			<Text size="sm" tone="faint" as="div">{@render helpSlot()}</Text>
		{:else if help}
			<div class="help" data-row-help>
				<Text size="sm" tone="faint" as="span">{help}</Text>
			</div>
		{/if}
	</div>
	<div class="ctl">{@render children?.()}</div>
</div>

<style>
	.row {
		display: grid;
		grid-template-columns: minmax(0, 1fr) var(--settings-ctl-w, 15rem);
		gap: var(--sp-2) var(--sp-6);
		align-items: center;
		padding: var(--sp-3) var(--sp-4);
		border-top: 1px solid var(--border);
	}
	.row:first-child {
		border-top: 0;
	}
	.row.wide {
		grid-template-columns: minmax(0, 1fr);
	}
	.row.disabled {
		opacity: 0.45;
	}
	.lbl {
		display: flex;
		flex-direction: column;
		gap: var(--sp-1);
		min-width: 0;
	}
	.head {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.lbl-line {
		display: inline-flex;
		align-items: center;
		gap: var(--sp-2);
		flex-wrap: wrap;
	}
	.pills {
		display: inline-flex;
		gap: var(--sp-2);
	}
	.help {
		line-height: 1.4;
		overflow-wrap: anywhere;
	}
	.info {
		all: unset;
		cursor: help;
		color: var(--text-faint);
		font-size: 0.875em;
		line-height: 1;
		padding: var(--sp-1);
		margin: calc(-1 * var(--sp-1));
	}
	.info:focus-visible {
		outline: 2px solid var(--accent);
		outline-offset: 2px;
		border-radius: var(--r-sm);
	}
	.ctl {
		display: flex;
		justify-content: flex-end;
		align-items: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.row.wide .ctl {
		display: block;
	}
	@media (max-width: 47.999rem) {
		.row {
			grid-template-columns: minmax(0, 1fr);
		}
		.ctl {
			justify-content: flex-start;
			width: 100%;
		}
		.row.inline {
			grid-template-columns: minmax(0, 1fr) auto;
		}
		.row.inline .ctl {
			justify-content: flex-end;
			width: auto;
		}
	}
</style>
