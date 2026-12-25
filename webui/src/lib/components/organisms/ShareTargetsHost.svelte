<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { useSessions } from '#lib/queries/index.ts';
	import { SHARE_TARGETS_EVENT, recentSessions, rememberSession, shareTargets } from '#lib/shareTargets.ts';
	import { sessionIdFromLocation } from '../../../routes/sessions/sessions.logic';
	import { SHARE_CACHE } from '../../../routes/share/share.logic';

	let { signedIn }: { signedIn: boolean } = $props();

	const sessions = useSessions(
		() => false,
		() => signedIn
	);
	const openId = $derived(sessionIdFromLocation(page.url.pathname, new URLSearchParams(page.url.search)));

	// A share made before the first sign-in waits for it; one of the account that leaves goes with it.
	let wasSignedIn = false;
	$effect(() => {
		if (signedIn) {
			wasSignedIn = true;
			return;
		}
		if (!wasSignedIn) return;
		wasSignedIn = false;
		void globalThis.caches?.delete(SHARE_CACHE).catch(() => {});
		if (location.pathname === '/share') void goto('/sessions', { replaceState: true });
	});

	let told = '';
	$effect(() => {
		if (signedIn && openId) rememberSession(openId);
		const list = sessions.data?.sessions;
		// A placeholder is the last list there was, maybe that of the account before.
		if (signedIn && (!list || sessions.isPlaceholderData)) return;
		const targets = signedIn && list ? shareTargets(list, recentSessions()) : [];
		const next = JSON.stringify(targets);
		if (next === told) return;
		told = next;
		window.dispatchEvent(new CustomEvent(SHARE_TARGETS_EVENT, { detail: targets }));
	});
</script>
