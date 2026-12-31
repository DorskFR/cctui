import { inPhoneApp } from './platform';

/** Where a click in the phone app leads inside the running page; null to leave it to
 *  the browser. A link of a message asks for a new tab. The app has none: it would
 *  load its own address anew, and end a running call with it. */
export function inPlace(e: MouseEvent, origin: string): string | null {
	if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return null;
	const link = (e.target as Element | null)?.closest?.('a[target="_blank"]') as HTMLAnchorElement | null;
	if (!link?.href || link.hasAttribute('download')) return null;
	const url = new URL(link.href);
	// What the server answers itself, a file or a picture, is no page of ours.
	if (url.origin !== origin || url.pathname.startsWith('/api/')) return null;
	return url.pathname + url.search + url.hash;
}

export function installOwnLinks(open: (href: string) => void): () => void {
	if (!inPhoneApp()) return () => {};
	const click = (e: MouseEvent) => {
		const href = inPlace(e, location.origin);
		if (href === null) return;
		e.preventDefault();
		open(href);
	};
	document.addEventListener('click', click);
	return () => document.removeEventListener('click', click);
}
