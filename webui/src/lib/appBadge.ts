type BadgeNavigator = Pick<Navigator, 'setAppBadge' | 'clearAppBadge'>;

/** Mirror `count` on the installed app's icon where the Badging API exists. */
export function setAppBadge(count: number, nav: Partial<BadgeNavigator> | undefined = globalThis.navigator): void {
	if (!nav?.setAppBadge || !nav.clearAppBadge) return;
	const done = count > 0 ? nav.setAppBadge(count) : nav.clearAppBadge();
	done.catch(() => {});
}
