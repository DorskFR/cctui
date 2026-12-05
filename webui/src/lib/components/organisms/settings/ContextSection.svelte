<script lang="ts">
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { Button } from '@dorsk/tsumikit';
	import SettingGroup from '#lib/components/molecules/SettingGroup.svelte';
	import SettingRow from '#lib/components/molecules/SettingRow.svelte';
	import SettingSection from '#lib/components/molecules/SettingSection.svelte';
	import { useContextItems } from '#lib/queries/index.ts';
	import { m } from '#lib/paraglide/messages.js';
	import { CONTEXT_ROUTE, contextReviewHref } from './settings.logic';

	const itemsQ = useContextItems();
	const items = $derived(itemsQ.data ?? []);
	const pending = $derived(items.filter((i) => i.pending).length);
	const summary = $derived(
		[
			m.settings_sheet_context_summary({
				rules: items.filter((i) => i.kind === 'rule').length,
				memories: items.filter((i) => i.kind === 'memory').length,
				prompts: items.filter((i) => i.kind === 'prompt').length
			}),
			pending ? m.settings_sheet_pending({ count: pending }) : ''
		]
			.filter(Boolean)
			.join(' · ')
	);

	onMount(() => {
		const to = contextReviewHref(location.search);
		if (to) void goto(to, { replaceState: true });
	});
</script>

<SettingSection id="context" icon="❖" title={m.settings_nav_context()}>
	<SettingGroup>
		<SettingRow label={m.settings_sheet_context_label()} help={summary} info={m.settings_context_intro()} selfLabelled inline>
			<Button size="sm" as="a" href={CONTEXT_ROUTE} data-context-open>{m.settings_sheet_open()}</Button>
		</SettingRow>
	</SettingGroup>
</SettingSection>
