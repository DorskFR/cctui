<script lang="ts">
	import { Progress, Text } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import GuideRow from './GuideRow.svelte';
	import { buildCurriculum, guideEntries, guideOptions, replayGuide } from '#lib/guides.ts';
	import type { GuideSectionId, GuideView } from '#lib/guides.ts';
	import {
		guideReady,
		guidesDone,
		READINESS,
		readinessHint,
		startFailureMessage
	} from '#lib/journey.ts';
	import { settings } from '#lib/settings.svelte.ts';
	import { toasts } from '#lib/toast.svelte.ts';
	import { m } from '#lib/paraglide/messages.js';

	let busy = $state<string | null>(null);
	let doneMap = $state<Record<string, boolean>>({});
	let readyMap = $state<Record<string, boolean>>({});
	let runtimeTick = $state(0);

	$effect(() => {
		const bump = () => runtimeTick++;
		const observer = new MutationObserver(bump);
		observer.observe(document.documentElement, { attributes: true, attributeFilter: ['lang'] });
		return () => observer.disconnect();
	});

	const entries = $derived.by(() => {
		void runtimeTick;
		return guideEntries();
	});

	$effect(() => {
		const ids = entries.map((e) => e.id);
		void settings.onboarding;
		let alive = true;
		void guidesDone(ids)
			.then((map) => {
				if (alive) doneMap = map;
			})
			.catch(() => undefined);
		void Promise.all(ids.filter((id) => id in READINESS).map(readiness))
			.then((pairs) => {
				if (alive) readyMap = Object.fromEntries(pairs);
			})
			.catch(() => undefined);
		return () => {
			alive = false;
		};
	});

	async function readiness(id: string): Promise<[string, boolean]> {
		try {
			return [id, await guideReady(id)];
		} catch {
			return [id, false];
		}
	}

	const curriculum = $derived(buildCurriculum(entries, settings.onboarding, doneMap));

	const SECTION_TITLE: Record<GuideSectionId, () => string> = {
		basics: () => m.settings_guides_section_basics(),
		setup: () => m.settings_guides_section_setup(),
		run: () => m.settings_guides_section_run(),
		master: () => m.settings_guides_section_master()
	};

	async function launch(guide: GuideView) {
		busy = guide.id;
		try {
			const say = startFailureMessage(await replayGuide(guide.id, guideOptions(guide, curriculum)));
			if (say) toasts.info(say);
		} catch {
			toasts.error(m.journey_unavailable());
		} finally {
			busy = null;
		}
	}
</script>

<div class="guides" data-help-guides>
	<SettingGroup>
		<SettingRow label={m.settings_guides_progress_label()} selfLabelled wide>
			<span class="overall">
				<Progress
					block
					value={curriculum.earnedXp}
					max={curriculum.totalXp || 1}
					label={m.settings_guides_progress_label()}
				/>
				<span class="totals">
					<Text size="sm" weight="semibold" as="span">
						{m.settings_guides_xp_earned({
							earned: curriculum.earnedXp,
							total: curriculum.totalXp
						})}
					</Text>
					<Text size="sm" tone="faint" as="span">
						{m.settings_guides_progress_count({
							done: curriculum.doneCount,
							total: curriculum.totalCount
						})}
					</Text>
				</span>
			</span>
		</SettingRow>
	</SettingGroup>

	{#each curriculum.sections as section (section.id)}
		<SettingGroup title={SECTION_TITLE[section.id]()}>
			{#if section.locked}
				<SettingRow
					label={m.settings_guides_locked()}
					help={m.settings_guides_section_locked_by({ guides: section.lockedBy.join(', ') })}
					selfLabelled
					wide
					disabled
				/>
			{/if}
			{#each section.guides as guide (guide.id)}
				<GuideRow
					{guide}
					busy={busy === guide.id}
					hint={readyMap[guide.id] === false ? readinessHint(guide.id) : undefined}
					onlaunch={launch}
				/>
			{/each}
		</SettingGroup>
	{:else}
		<SettingGroup>
			<SettingRow label={m.settings_guides_empty()} selfLabelled wide />
		</SettingGroup>
	{/each}
</div>

<style>
	.guides {
		display: grid;
		gap: var(--sp-6);
	}
	.overall {
		display: flex;
		flex-direction: column;
		gap: var(--sp-2);
		width: 100%;
	}
	.totals {
		display: flex;
		align-items: baseline;
		justify-content: space-between;
		gap: var(--sp-2);
	}
</style>
