import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { navItems } from '#lib/navItems.ts';

const src = (rel: string) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), 'utf8');

const markup = (file: string) =>
	file
		.replace(/<script[\s\S]*?<\/script>/g, '')
		.replace(/<style[\s\S]*?<\/style>/g, '')
		.replace(/<!--[\s\S]*?-->/g, '');

const HEADERS: Record<string, { route: string; head: string }> = {
	'/': { route: './+page.svelte', head: './+page.svelte' },
	'/bookmarks': { route: './bookmarks/+page.svelte', head: './bookmarks/+page.svelte' },
	'/accounts': {
		route: './accounts/+page.svelte',
		head: '../lib/components/organisms/accounts/AccountsPanel.svelte'
	},
	'/context': {
		route: './context/+page.svelte',
		head: '../lib/components/organisms/context/ContextHeader.svelte'
	},
	'/schedules': { route: './schedules/+page.svelte', head: './schedules/+page.svelte' },
	'/webhooks': { route: './webhooks/+page.svelte', head: './webhooks/+page.svelte' },
	'/settings': { route: './settings/[page]/+page.svelte', head: './settings/[page]/+page.svelte' },
	'/settings/events': {
		route: './settings/[page]/+page.svelte',
		head: '../lib/components/organisms/events/EventsPanel.svelte'
	},
	'/activity': { route: './activity/+page.svelte', head: './activity/+page.svelte' },
	'/help': { route: './help/+page.svelte', head: './help/+page.svelte' }
};

const OWN_TOOLBAR = new Set(['/sessions']);

function afterHead(html: string): string {
	const open = html.indexOf('<PageHead');
	const selfClosed = /^<PageHead\b[^>]*?\/>/.exec(html.slice(open));
	const end = selfClosed ? open + selfClosed[0].length : html.indexOf('</PageHead>', open) + '</PageHead>'.length;
	return html.slice(end);
}

describe('page headers', () => {
	it('covers every page of the main nav', () => {
		for (const { href } of navItems()) {
			if (OWN_TOOLBAR.has(href)) continue;
			expect(HEADERS, href).toHaveProperty([href]);
		}
	});

	for (const [href, { route, head }] of Object.entries(HEADERS)) {
		describe(href, () => {
			const html = markup(src(head));

			it('renders exactly one PageHead', () => {
				expect(html.match(/<PageHead\b/g) ?? []).toHaveLength(1);
				const ownHead = Object.values(HEADERS).some((h) => h.head === route);
				if (route !== head && !ownHead) expect(markup(src(route))).not.toMatch(/<PageHead\b/);
			});

			it('does not wrap the PageHead in a header block', () => {
				const before = html.slice(0, html.indexOf('<PageHead'));
				const opened = (before.match(/<header\b/g) ?? []).length;
				const closed = (before.match(/<\/header>/g) ?? []).length;
				expect(opened - closed).toBe(0);
			});

			it('puts no subtitle, description or text between the PageHead and the content', () => {
				const next = afterHead(html).trimStart();
				expect(next.startsWith('<') || next.startsWith('{')).toBe(true);
				expect(next).not.toMatch(/^<(Text|p|small|span|Callout)\b/);
				expect(next).not.toMatch(/^\{m\./);
			});
		});
	}

	it('carries explanatory copy in the info tooltip, never a *_subtitle under the title', () => {
		for (const { head } of Object.values(HEADERS)) {
			const html = markup(src(head));
			const outsideHead = html.replace(/<PageHead\b[^>]*>/g, '');
			expect(outsideHead, head).not.toMatch(/m\.\w+_subtitle\(\)/);
		}
	});
});
