import { afterAll, expect, it } from 'vitest';
import { hostHref, pageBasePath, pageNavItems, pluginPath, resolvePageState } from './pageRoute';
import type { PluginInfo } from './types';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 5) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));

const base = pageBasePath('demo');
const paths = (of: string[], max: number): string[] => (max === 0 ? [''] : ['', ...of.flatMap((c) => paths(of, max - 1).map((t) => c + t))]);

// A plugin sees its own path from the root, without a last slash, and the root for any address that
// is not its own, a sibling whose name starts the same included. Every tail of up to four pieces.
it('shows a plugin its path', () => {
	for (const tail of paths(['/', 'a', 'x/'], 4)) {
		const own = tail.startsWith('/') && tail !== '/';
		same(tail, pluginPath(base, base + tail), own ? tail.replace(/(.)\/$/, '$1') : '/');
	}
	for (const other of ['', '/', '/apps', '/sessions/apps/demo/x']) same(other, pluginPath(base, other), '/');
	settle();
});

// Wherever a plugin navigates, the browser ends up on the plugin's own pages; a plain path arrives as
// written, without a last slash. Every path of up to five pieces, dots, encoded dots, backslashes and
// schemes among them, read as the browser reads them.
it('keeps a plugin on its pages', () => {
	for (const path of paths(['/', '..', '.', '%2E', 'a', '\\', '\t', 'x:'], 5)) {
		const href = hostHref(base, path);
		const { origin, pathname } = new URL(href, 'http://host');
		cases++;
		if (origin !== 'http://host' || (pathname !== base && !pathname.startsWith(`${base}/`))) same(path, href, 'a page of the plugin');
		if (/^[a/]*$/.test(path) && !path.startsWith('//')) same(path, href, `${base}/${path.replace(/^\//, '')}`.replace(/\/$/, ''));
	}
	const table = [['/pr/1?tab=a#b', '/pr/1?tab=a#b'], ['a/../b', '/a/../b'], ['?q=1', '/?q=1'], ['https://x/y', ''], ['JavaScript:x', ''], ['//x/y', ''], ['/../../x?a', '']];
	for (const [path, want] of table) same(path, hostHref(base, path), base + want);
	settle();
});

// The page of a plugin: a bad name, one not installed, one without a page, one switched off or without
// its code, else what the loader says. Every combination.
it('says what the page shows', () => {
	for (const id of ['demo', 'gone', 'Bad Id', '', 'a'.repeat(41)])
		for (const page of [null, { title: 'T' }])
			for (const web of [null, '/w.js'])
				for (const on of [undefined, false, true])
					for (const mod of [null, { status: 'loading' }, { status: 'ready' }, { status: 'failed' }, { status: 'failed', error: 'boom' }] as const) {
						const info = { id: 'demo', page, web } as PluginInfo;
						const want = id === 'gone' ? { status: 'unknown' }
							: id !== 'demo' ? { status: 'invalid' }
							: !page ? { status: 'no-page', info }
							: !web || !on ? { status: 'not-enabled', info }
							: { status: mod?.status ?? 'loading', info, ...(mod?.status === 'failed' ? { error: 'error' in mod ? mod.error : 'load failed' } : {}) };
						const got = resolvePageState({ id, list: [info], enabled: { demo: on } as Record<string, boolean>, moduleState: () => mod });
						same([id, page, web, on, mod], got, want);
						const shown = id === 'demo' && page && web && on;
						if (id === 'demo') same([page, web, on], pageNavItems([info], { demo: on } as Record<string, boolean>), shown ? [{ href: base, label: 'T', iconName: 'grid' }] : []);
					}
	for (const title of ['', 'T'])
		for (const own of [undefined, 'eye'])
			for (const icon of [null, 'upload']) {
				const info = { id: 'demo', name: 'Demo', web: 'w', icon, page: { title, icon: own } } as PluginInfo;
				same([title, own, icon], pageNavItems([info], { demo: true }), [{ href: base, label: title || 'Demo', iconName: own ?? icon ?? 'grid' }]);
			}
	settle();
});
