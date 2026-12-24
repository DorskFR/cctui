import { expect, test, type Locator, type Page } from '@playwright/test';
import { SESSIONS, waitForDrawerOpen } from './drawer.fixture';
import { stubApi } from './tiles.fixture';

const PLUGIN = {
	id: 'demo',
	name: 'Demo',
	description: '',
	version: '0.0.1',
	icon: 'eye',
	web: '/plugins/demo/web/index.js?v=edges001',
	page: null,
	styles: [],
	skills: [],
	enabled: true,
	settings: [],
	config: {},
	instanceSettings: [],
	instanceSettingValues: {},
	backend: false
};

// A Svelte 5 component is a function of its anchor, so the stub needs no build.
const BUNDLE = `export default {
	cctuiApi: 1,
	sessionPane(anchor) {
		const el = document.createElement('p');
		el.textContent = 'Demo pane';
		anchor.before(el);
	}
};`;

const host = (page: Page) => page.locator('[data-journey="plugin-pane"]');
const drawer = (page: Page) => page.getByRole('dialog', { name: 'Conversation' });
const paneGrip = (page: Page) => host(page).getByRole('separator');
const drawerGrip = (page: Page) => page.getByRole('separator', { name: 'Resize Conversation' });

async function openPane(page: Page, size: { width: number; height: number }) {
	await page.setViewportSize(size);
	await stubApi(page, SESSIONS, { settings: { plugins: { enabled: { demo: true }, config: {} } } });
	await page.route('**/api/v1/plugins', (route) => route.fulfill({ json: [PLUGIN] }));
	await page.route('**/plugins/demo/web/index.js*', (route) =>
		route.fulfill({ body: BUNDLE, contentType: 'text/javascript' })
	);
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	await page.locator('[data-journey="plugin"][data-plugin="demo"]').first().click();
	await expect(host(page)).toBeVisible();
}

async function box(locator: Locator) {
	const b = await locator.boundingBox();
	if (!b) throw new Error('element has no bounding box');
	return { left: b.x, right: b.x + b.width, width: b.width };
}

async function drag(page: Page, grip: Locator, dx: number) {
	const b = await grip.boundingBox();
	if (!b) throw new Error('grip has no bounding box');
	// Off-centre: the middle of the drawer's grip can sit under page content.
	const x = b.x + b.width / 2;
	const y = b.y + b.height / 3;
	await page.mouse.move(x, y);
	await page.mouse.down();
	await page.mouse.move(x + dx, y, { steps: 6 });
	await page.mouse.up();
}

const gap = async (page: Page) =>
	Math.abs((await box(host(page))).right - (await box(drawer(page))).left);
const width = async (locator: Locator) => Math.round((await box(locator)).width);

test('1440 px: the pane stays against the drawer and keeps its dragged width as the drawer resizes', async ({
	page
}) => {
	await openPane(page, { width: 1440, height: 900 });
	await expect.poll(() => gap(page), { message: 'edges touch on open' }).toBeLessThanOrEqual(1);
	expect(await width(host(page))).toBe(480);

	await drag(page, paneGrip(page), 120);
	await expect.poll(() => width(host(page)), { message: 'dragging the pane grip' }).toBe(360);
	expect(await gap(page)).toBeLessThanOrEqual(1);

	const before = await width(drawer(page));
	await drag(page, drawerGrip(page), 200);
	await expect.poll(() => width(drawer(page)), { message: 'dragging the drawer grip' }).toBe(before - 200);
	await expect.poll(() => gap(page), { message: 'edges touch after a drawer drag' }).toBeLessThanOrEqual(1);
	expect(await width(host(page))).toBe(360);

	await drag(page, paneGrip(page), -140);
	await expect.poll(() => width(host(page)), { message: 'dragging the pane grip again' }).toBe(500);
	expect(await gap(page)).toBeLessThanOrEqual(1);
});

test('1440 px: the pane starts against a drawer reopened at a stored width', async ({ page }) => {
	await page.addInitScript(() => localStorage.setItem('cctui_drawer_width', '640'));
	await openPane(page, { width: 1440, height: 900 });
	expect(await width(drawer(page))).toBe(640);
	await expect.poll(() => gap(page)).toBeLessThanOrEqual(1);
	expect(await width(host(page))).toBe(480);
});

test('1000 px: beside a drawer that leaves too little room the pane keeps its minimum width on screen', async ({
	page
}) => {
	await openPane(page, { width: 1000, height: 800 });
	await expect.poll(() => width(host(page))).toBe(240);
	expect((await box(host(page))).left).toBeGreaterThanOrEqual(0);
	const covered = await host(page).evaluate((el) => {
		const b = el.getBoundingClientRect();
		return [20, b.height / 3, b.height - 20].some(
			(y) => !el.contains(document.elementFromPoint(b.right - 20, b.top + y))
		);
	});
	expect(covered, 'the conversation does not paint over the pane').toBe(false);
});

test('390 px: the pane takes the whole drawer', async ({ page }) => {
	await openPane(page, { width: 390, height: 844 });
	const pane = await box(host(page));
	expect(pane).toEqual(await box(drawer(page)));
	expect(pane.left).toBe(0);
	await expect(paneGrip(page)).toHaveCount(0);
});

for (const side of ['left', 'right'] as const) {
	test(`1440 px: in a conversation docked ${side} the pane takes its place`, async ({ page }) => {
		await page.setViewportSize({ width: 1440, height: 900 });
		await stubApi(page, SESSIONS, {
			settings: {
				plugins: { enabled: { demo: true }, config: {} },
				conversationDock: { enabled: true, side, width: 560 }
			}
		});
		await page.route('**/api/v1/plugins', (route) => route.fulfill({ json: [PLUGIN] }));
		await page.route('**/plugins/demo/web/index.js*', (route) =>
			route.fulfill({ body: BUNDLE, contentType: 'text/javascript' })
		);
		await page.goto('/sessions');
		await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
		await page.locator('[data-journey="plugin"][data-plugin="demo"]').first().click();
		const dock = page.locator('[data-journey="conversation-dock"]');
		await expect(host(page)).toBeVisible();
		const [pane, place] = [await box(host(page)), await box(dock)];
		expect(pane.left).toBeGreaterThanOrEqual(place.left - 1);
		expect(pane.right).toBeLessThanOrEqual(place.right + 1);
		expect(pane.width).toBeGreaterThan(place.width - 4);
		await expect(dock.locator('[data-journey="composer"]')).toBeHidden();
		const covered = await host(page).evaluate((el) => {
			const b = el.getBoundingClientRect();
			return [20, b.height / 2, b.height - 20].some(
				(y) => !el.contains(document.elementFromPoint(b.left + b.width / 2, b.top + y))
			);
		});
		expect(covered, 'nothing paints over the pane').toBe(false);
	});
}
