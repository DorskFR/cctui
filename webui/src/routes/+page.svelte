<script lang="ts">
	import { useMe, useSessionStats, useSessions, useTokenStats, useUsers } from '#lib/queries/index.ts';
	import { m } from '#lib/paraglide/messages.js';
	import SessionPeriodSummary from '#lib/components/organisms/overview/SessionPeriodSummary.svelte';
	import QuotaLedgerCard from '#lib/components/organisms/stats/QuotaLedgerCard.svelte';
	import SessionTiles from '#lib/components/organisms/stats/SessionTiles.svelte';
	import WindowsTable from '#lib/components/molecules/WindowsTable.svelte';
	import UsageAnalyticsSection from '#lib/components/organisms/overview/UsageAnalyticsSection.svelte';
	import { Card, Cluster, Link, Stack, Text } from '@dorsk/tsumikit';
	import PageHead from '#lib/components/molecules/PageHead.svelte';
	import UserFilter from '#lib/components/molecules/UserFilter.svelte';
	import { needsInputHref } from '#lib/stats/sessions.ts';

	const me = useMe();
	const isAdmin = $derived(me.data?.role === 'admin');
	const allUsers = useUsers(() => isAdmin);
	let users = $state<string[]>([]);

	const stats = useSessionStats(() => users);
	const tokens = useTokenStats(() => users);
	const sessions = useSessions(() => false);

	const needs = $derived(stats.data?.needs_input ?? 0);
	const openHref = $derived(
		users.length ? '/sessions' : needsInputHref(sessions.data?.sessions ?? [])
	);
</script>

<Stack gap="var(--sp-3)">
	<PageHead title={m.home_usage_page_title()}>
		{#if isAdmin}<UserFilter users={allUsers.data ?? []} bind:selected={users} />{/if}
	</PageHead>

	<Stack gap="var(--sp-5)">
		<SessionTiles {users} />

		{#if needs > 0}
			<Cluster gap="var(--sp-2)" align="center">
				<Text tone="warn">{m.home_needs_input_line({ count: needs })}</Text>
				<Link href={openHref}>{m.home_needs_input_open()}</Link>
			</Cluster>
		{/if}

		<SessionPeriodSummary stats={stats.data} />

		<Card padding="none" data-journey="windows"><WindowsTable windows={tokens.data} /></Card>

		<QuotaLedgerCard />

		<div data-journey="analytics"><UsageAnalyticsSection {users} /></div>
	</Stack>
</Stack>
