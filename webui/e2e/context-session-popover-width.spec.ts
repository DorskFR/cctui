import { expect, test } from '@playwright/test';
import { resize, session, stubApi } from './tiles.fixture';
import { settled, waitForDrawerOpen } from './drawer.fixture';

const SESSIONS = Array.from({ length: 3 }, (_, i) => session(i));

const ref = (id: string, kind: string, title: string) => ({ id, kind, name: id, title, version: 7, source: 'this_machine' });
const ATTACHED = {
	rules: [
		ref('r1', 'rule', 'Prefer short sentences when describing a change in the summary'),
		ref('r2', 'rule', 'Group related questions together and offer a recommended option for each of them'),
		ref('r3', 'rule', 'an-unbroken-slug-that-has-no-spaces-anywhere-and-keeps-going-past-the-edge')
	],
	memories: [ref('m1', 'memory', 'Keep every generated report in a single self-contained page with a long descriptive title')]
};

const VIEWPORTS = [
	{ width: 1680, height: 1034 },
	{ width: 390, height: 844 }
];

test('the session context popover never scrolls sideways', async ({ page }) => {
	await stubApi(page, SESSIONS);
	await page.route(
		(url) => url.pathname === '/api/v1/context',
		(route) => route.fulfill({ json: [] })
	);
	await page.route(
		(url) => /^\/api\/v1\/sessions\/[^/]+\/context$/.test(url.pathname),
		(route) => route.fulfill({ json: ATTACHED })
	);
	await page.setViewportSize(VIEWPORTS[0]);
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);

	for (const viewport of VIEWPORTS)
		await test.step(`${viewport.width}px`, async () => {
			await resize(page, viewport);
			await page.locator('[data-journey="session-context"]').click();
			const sel = '[data-journey="session-context"] + [popover]';
			const pop = page.locator(sel);
			await expect(pop.locator('li')).toHaveCount(4);
			await settled(page, sel);

			const m = await pop.evaluate((el) => {
				const r = el.getBoundingClientRect();
				const panel = el.querySelector<HTMLElement>('.panel')!;
				return {
					pop: { scroll: el.scrollWidth, client: el.clientWidth },
					panel: { scroll: panel.scrollWidth, client: panel.clientWidth },
					left: r.left,
					right: r.right,
					vw: window.innerWidth
				};
			});
			expect(m.pop.scroll, 'popover scrollWidth').toBeLessThanOrEqual(m.pop.client);
			expect(m.panel.scroll, 'panel scrollWidth').toBeLessThanOrEqual(m.panel.client);
			expect(m.left).toBeGreaterThanOrEqual(0);
			expect(m.right).toBeLessThanOrEqual(m.vw);

			await page.locator('[data-journey="session-context"]').click();
			await expect(pop).toBeHidden();
		});
});
