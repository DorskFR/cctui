<script lang="ts">
	import { asset, resolve } from '$app/paths';
	import { page } from '$app/state';
	import '@dorsk/tsumikit/styles/app.css';
	import '../app.css';
	import { AppShell, Link, NavItem, NavSection, ThemePicker } from '@dorsk/tsumikit';

	import Search from '#lib/components/Search.svelte';

	let { data, children } = $props();
</script>

<AppShell stickySidebar>
	{#snippet header()}
		<a class="brand" href={resolve('/')}>
			<img src={asset('favicon.svg')} alt="" width="24" height="24" />
			cctui
		</a>
		<div class="actions">
			<Search />
			<Link href="https://github.com/DorskFR/cctui" tone="muted">GitHub</Link>
			<ThemePicker auto />
		</div>
	{/snippet}
	{#snippet sidebar()}
		<nav aria-label="Documentation">
			{#each data.sections as section (section.label)}
				<NavSection label={section.label}>
					{#each section.links as link (link.slug)}
						<NavItem href={link.href} label={link.title} active={page.url.pathname === link.href} />
					{/each}
				</NavSection>
			{/each}
		</nav>
	{/snippet}
	{@render children()}
</AppShell>

<style>
	.brand {
		display: flex;
		align-items: center;
		gap: var(--sp-2);
		color: var(--text);
		font-weight: var(--fw-semibold);
		text-decoration: none;
	}
	.actions {
		display: flex;
		align-items: center;
		flex: 1;
		justify-content: flex-end;
		gap: var(--sp-3);
		margin-inline-start: auto;
	}
</style>
