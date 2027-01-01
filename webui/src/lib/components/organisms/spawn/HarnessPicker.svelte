<script lang="ts">
	// One row of harness options at the height of a select. Where a name would
	// not fit beside its logo, every option shows its logo only and the field's
	// label carries the chosen name.
	import { familyAccent, type pickableHarnesses } from '#lib/harnesses.ts';
	import { AutoGrid, Field, OptionButton, Text } from '@dorsk/tsumikit';
	import BrandLogo from '#lib/components/atoms/BrandLogo.svelte';
	import { m } from '#lib/paraglide/messages.js';

	let {
		harnesses,
		value,
		onpick
	}: {
		harnesses: ReturnType<typeof pickableHarnesses>;
		value: string;
		onpick: (id: string) => void;
	} = $props();

	let compact = $state(false);
	const chosen = $derived(harnesses.find((h) => h.id === value)?.label);
	const label = $derived(
		compact && chosen ? `${m.spawn_field_harness()} · ${chosen}` : m.spawn_field_harness()
	);

	// The clip keeps a long hidden name from widening the form's scroll area.
	const optionStyle = $derived(
		`position: relative; min-height: var(--option-height); padding-block: 0${compact ? '; overflow: clip' : ''}`
	);

	const px = (v: string) => Number.parseFloat(v) || 0;

	// A hidden name is clipped, not collapsed: its width stays measurable, so the
	// answer does not depend on the state it sets.
	function namesFit(row: HTMLElement): boolean {
		const tiles = [...row.querySelectorAll<HTMLElement>('.tile')];
		const gap = px(getComputedStyle(row.firstElementChild ?? row).columnGap);
		const share = (row.clientWidth - gap * (tiles.length - 1)) / tiles.length;
		return tiles.every((tile) => {
			const card = getComputedStyle(tile.parentElement ?? tile);
			const edges =
				px(card.paddingLeft) + px(card.paddingRight) + 2 * px(card.borderLeftWidth);
			const logo = tile.querySelector('svg')?.getBoundingClientRect().width ?? 0;
			const name = tile.querySelector<HTMLElement>('.name')?.offsetWidth ?? 0;
			return Math.ceil(edges + logo + px(getComputedStyle(tile).columnGap) + name) <= share;
		});
	}

	function fitNames(row: HTMLElement) {
		void harnesses;
		const measure = () => {
			compact = row.clientWidth > 0 && !namesFit(row);
		};
		measure();
		const seen = new ResizeObserver(measure);
		seen.observe(row);
		for (const name of row.querySelectorAll('.name')) seen.observe(name);
		return () => seen.disconnect();
	}
</script>

<Field {label}>
	<div class="harnesses" class:compact {@attach fitNames}>
		<AutoGrid
			template={compact
				? 'repeat(auto-fit, minmax(var(--touch-target), 1fr))'
				: `repeat(${harnesses.length}, minmax(0, 1fr))`}
			align="stretch"
			gap="var(--sp-2)"
			role="radiogroup"
			aria-label={m.spawn_profile_harness_aria()}
		>
			{#each harnesses as h (h.id)}
				<OptionButton
					row
					selected={value === h.id}
					role="radio"
					aria-checked={value === h.id}
					title={compact ? h.label : undefined}
					style="--accent: {familyAccent(h.family)}; {optionStyle}"
					onclick={() => onpick(h.id)}
				>
					<span class="tile">
						<BrandLogo adapter={h.id} size={18} />
						<span class="name"><Text>{h.label}</Text></span>
					</span>
				</OptionButton>
			{/each}
		</AutoGrid>
	</div>
</Field>

<style>
	.harnesses {
		--option-height: var(--control-height-default);
		min-width: 0;
	}
	@media (pointer: coarse) {
		.harnesses {
			--option-height: var(--touch-target);
		}
	}
	.tile {
		display: flex;
		align-items: center;
		justify-content: center;
		gap: var(--sp-2);
		min-width: 0;
	}
	.name {
		flex: none;
		white-space: nowrap;
	}
	.compact .name {
		position: absolute;
		inset: 0 auto auto 0;
		width: max-content;
		clip-path: inset(50%);
		pointer-events: none;
	}
</style>
