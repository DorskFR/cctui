import { expect, test, type Page } from '@playwright/test';
import { visit, waitForDrawerOpen } from './drawer.fixture';
import { resize, session, stubApi, transcript } from './tiles.fixture';

const NAME = 'header layout stress session with a rather long descriptive title';
const FRESH = 'fresh window session';

const stress = {
	...session(0),
	name: NAME,
	model: 'claude-opus-5-5[1m]',
	effort: 'high',
	context_tokens: 280_000,
	context_window: 1_000_000,
	working_dir: '/home/user/Documents/Development/Base/some-project/packages/skills',
	metadata: { git_branch: 'feature/a-really-long-branch-name-for-the-layout-check' },
	account_name: 'personal',
	next_session_id: session(1).id,
	token_usage: {
		tokens_in: 320,
		tokens_out: 99_000,
		cost_usd: 0,
		cache_read_tokens: 28_400_000,
		cache_creation_tokens: 1_700_000
	}
};

const fresh = {
	...session(6),
	name: FRESH,
	model: 'claude-opus-5-5[1m]',
	context_tokens: 30_000,
	context_window: 1_000_000,
	token_usage: { tokens_in: 12, tokens_out: 4_000, cost_usd: 0, cache_read_tokens: 26_000, cache_creation_tokens: 4_000 }
};

const CODEX = 'codex model editor session';
const codex = { ...session(7), name: CODEX, adapter_id: 'codex', model: 'gpt-6.2-sol', effort: 'medium' };

const PANELS = 'panel toggles session';
const panelled = { ...session(8), name: PANELS, adapter_id: 'claude-code', next_session_id: session(1).id };

const SESSIONS = [stress, ...Array.from({ length: 5 }, (_, i) => session(i + 1)), fresh, codex, panelled];

type Box = { x: number; y: number; width: number; height: number };

const pluginInfo = (id: string) => ({
	id,
	name: id,
	description: '',
	version: '0.0.1',
	icon: 'eye',
	web: `/plugins/${id}/web/index.js`,
	page: null,
	styles: [],
	skills: [],
	enabled: true,
	settings: [],
	config: {},
	instanceSettings: [],
	instanceSettingValues: {},
	backend: false
});

async function open(
	page: Page,
	viewport: { width: number; height: number },
	name = NAME,
	{ plugins = [], drawer }: { plugins?: string[]; drawer?: number } = {}
) {
	const enabled = Object.fromEntries(plugins.map((id) => [id, true]));
	await stubApi(page, SESSIONS, { conversation: (id) => transcript(id), settings: { plugins: { enabled } } });
	await page.route('**/api/v1/plugins', (route) => route.fulfill({ json: plugins.map(pluginInfo) }));
	await page.route('**/plugins/*/web/index.js', (route) =>
		route.fulfill({ body: 'export default { cctuiApi: 1, sessionPane: function () {} };', contentType: 'text/javascript' })
	);
	if (drawer) await page.addInitScript((w) => localStorage.setItem('cctui_drawer_width', String(w)), drawer);
	await page.setViewportSize(viewport);
	await page.goto('/sessions');
	await page.locator('[data-journey="search"]').waitFor();
	await page.locator('[data-journey="session"]', { hasText: name }).locator('[data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	await page.locator('[data-journey="header"]').waitFor();
	await page.evaluate(() => document.fonts.ready);
}

const boxes = (page: Page, selector: string) =>
	page.evaluate((sel) => {
		return [...document.querySelectorAll<HTMLElement>(sel)]
			.map((el) => {
				const r = el.getBoundingClientRect();
				const label = el.getAttribute('aria-label') || el.getAttribute('data-journey') || el.className.toString() || el.tagName;
				return { label, x: r.x, y: r.y, width: r.width, height: r.height };
			})
			.filter((b) => b.width > 0 && b.height > 0);
	}, selector);

const overlaps = (a: Box, b: Box) =>
	a.x < b.x + b.width - 0.5 && b.x < a.x + a.width - 0.5 && a.y < b.y + b.height - 0.5 && b.y < a.y + a.height - 0.5;

function expectDisjoint(items: (Box & { label: string })[]) {
	for (let i = 0; i < items.length; i++)
		for (let j = i + 1; j < items.length; j++)
			expect(overlaps(items[i], items[j]), `${items[i].label} overlaps ${items[j].label}`).toBe(false);
}

const centre = (b: Box) => b.y + b.height / 2;

function rows(items: Box[]) {
	const centres = items.map(centre).sort((a, b) => a - b);
	let n = 0;
	let last = -Infinity;
	for (const c of centres) {
		if (c - last > 6) n++;
		last = c;
	}
	return n;
}

const BAR = '[data-journey="header"] .dbar [data-tsu="Toolbar"] > :is(button, div.tblock, [data-tsu="Popover"], [data-tsu="Menu"])';
const SUB = '[data-journey="header"] .tsub > *';
const LINE = '[data-journey="header"] .tline > *';
const TOOLS =
	'.tbhost .toolbar :is([data-journey="head-thread"], [data-journey="quick"], [data-journey="filter-menu"], .auto, [data-journey="terminal"], [data-journey="plugin"], [data-journey="panels"], [data-journey="session-context"], [aria-label="Pins"])';

async function checkLayout(page: Page, width: number) {
	const bar = await boxes(page, BAR);
	expect(bar.length).toBeGreaterThanOrEqual(5);
	expectDisjoint(bar);
	for (const b of bar) {
		expect(b.x, b.label).toBeGreaterThanOrEqual(-0.5);
		expect(b.x + b.width, b.label).toBeLessThanOrEqual(width + 0.5);
	}
	expect(rows(bar), 'header bar rows').toBe(1);

	const tblock = (await boxes(page, '[data-journey="header"] .tblock'))[0];
	const back = (await boxes(page, '[data-journey="header"] [aria-label="Back"]'))[0];
	expect(Math.abs(centre(back) - centre(tblock)), 'chevron centred on the title block').toBeLessThanOrEqual(2);

	for (const sel of [LINE, SUB]) {
		const parts = await boxes(page, sel);
		expectDisjoint(parts);
		for (const p of parts) expect(p.x + p.width, `${p.label} inside the title block`).toBeLessThanOrEqual(tblock.x + tblock.width + 1);
	}
	const spill = await page.locator('[data-journey="header"] .tsub').evaluate((el) => el.scrollWidth - el.clientWidth);
	expect(spill, 'subtitle fits its line').toBeLessThanOrEqual(1);

	const tools = await boxes(page, TOOLS);
	expect(tools.length).toBeGreaterThanOrEqual(3);
	expectDisjoint(tools);
	for (const t of tools) expect(t.x + t.width, t.label).toBeLessThanOrEqual(width + 0.5);
	expect(rows(tools), 'toolbar rows').toBe(1);

	const head = await page.locator('[data-journey="header"]').evaluate((el) =>
		[...el.children].filter((c) => c.getBoundingClientRect().height > 0).length
	);
	expect(head, 'header holds only the bar').toBe(1);

	await checkToolbarFits(page);
}

async function checkToolbarFits(page: Page) {
	const spill = await page.locator('.tbhost .toolbar').evaluate((bar) => {
		const tag = bar.querySelector('.tagbar') as HTMLElement;
		const r = bar.getBoundingClientRect();
		const right = r.right - parseFloat(getComputedStyle(bar).paddingRight);
		const out = [...bar.querySelectorAll<HTMLElement>('.behbar > *')].filter((el) => el.getBoundingClientRect().right > right + 0.5);
		return { bar: bar.scrollWidth - bar.clientWidth, tag: tag.scrollWidth - tag.clientWidth, out: out.length };
	});
	expect(spill, 'toolbar content fits, nothing clipped').toEqual({ bar: 0, tag: 0, out: 0 });
	const overflow = await page.evaluate(() => document.scrollingElement!.scrollWidth - window.innerWidth);
	expect(overflow).toBeLessThanOrEqual(1);
}

const QUICK = ['Assistant', 'User', 'Tools'];

async function checkQuickLabels(page: Page, shown: boolean) {
	for (const name of QUICK) {
		const btn = page.locator('.tbhost [data-journey="quick"]', { has: page.locator('.qlbl', { hasText: name }) });
		await expect(page.getByRole('button', { name, exact: true }).and(btn)).toBeVisible();
		await expect(btn.locator('svg[data-tsu="Icon"]')).toBeVisible();
		if (shown) await expect(btn.locator('.qlbl')).toBeVisible();
		else await expect(btn.locator('.qlbl')).toBeHidden();
	}
	const square = await page.locator('.tbhost [data-journey="quick"]').evaluateAll((els) =>
		els.map((el) => Math.round(el.getBoundingClientRect().width))
	);
	if (!shown) expect(square, 'icon-only toggles stay square').toEqual([24, 24, 24]);
	else for (const w of square) expect(w).toBeGreaterThan(24);
}

const panelButtons = (page: Page) =>
	page.locator('.tbhost .behbar > :is([data-journey="terminal"], [data-journey="plugin"])');

async function shoot(page: Page, file: string, below?: string) {
	const head = (await page.locator('[data-journey="header"]').boundingBox())!;
	const tools = (await page.locator('.tbhost').boundingBox())!;
	const extra = below ? (await page.locator(below).boundingBox())! : null;
	const bottom = Math.max(tools.y + tools.height, extra ? extra.y + extra.height + 8 : 0);
	await page.screenshot({
		path: test.info().outputPath(file),
		clip: { x: head.x, y: head.y, width: head.width, height: bottom - head.y }
	});
}

async function checkQuickToggles(page: Page) {
	const quick = page.locator('.tbhost [data-journey="quick"]');
	await expect(quick).toHaveCount(3);
	for (const [i, name] of ['Assistant', 'User', 'Tools'].entries()) {
		await expect(quick.nth(i)).toBeVisible();
		await expect(quick.nth(i)).toHaveAttribute('aria-label', name);
	}
	await expect(page.locator('.tbhost [data-journey="filter-menu"] .dot')).toHaveCount(0);
	const user = page.locator('.tbhost [data-journey-key="user"]');
	await expect(user).toHaveAttribute('aria-pressed', 'true');
	await user.click();
	await expect(user).toHaveAttribute('aria-pressed', 'false');
	await user.focus();
	await page.keyboard.press('Space');
	await expect(user).toHaveAttribute('aria-pressed', 'true');

	const thread = page.locator('.tbhost [data-journey="head-thread"]');
	await expect(thread).toBeVisible();
	await expect(page.locator('[data-journey="header"] [data-journey="head-thread"]')).toHaveCount(0);
	const t = (await thread.boundingBox())!;
	const q = (await quick.first().boundingBox())!;
	expect(t.x + t.width, 'history menu sits before the quick toggles').toBeLessThanOrEqual(q.x);
	expect(Math.abs(t.y + t.height / 2 - (q.y + q.height / 2)), 'history menu on the toolbar row').toBeLessThanOrEqual(2);
}

async function checkPanel(page: Page, w: number) {
	const panel = page.locator('[data-journey="head-details"] + [popover]');
	await expect(panel).toBeVisible();
	const p = (await panel.boundingBox())!;
	expect(p.x, 'popover left edge').toBeGreaterThanOrEqual(0);
	expect(p.x + p.width, 'popover right edge').toBeLessThanOrEqual(w);
	const pad = await panel.evaluate((el) => {
		const cs = getComputedStyle(el);
		return { left: parseFloat(cs.paddingLeft), top: parseFloat(cs.paddingTop) };
	});
	expect(pad.left, 'panel inline padding').toBeGreaterThanOrEqual(10);
	expect(pad.top, 'panel block padding').toBeGreaterThanOrEqual(6);
	const width = await panel.evaluate((el) => (el as HTMLElement).offsetWidth);
	expect(width, 'fixed panel width, so content landing late cannot widen it').toBeCloseTo(Math.min(24 * 16, w - 12), 0);
	await expect(panel.getByTestId('details-model').locator('.adapter')).toBeVisible();
}

/** The next width starts with the popover shut. */
async function shutDetails(page: Page) {
	await page.locator('[data-journey="head-details"]').click();
	await expect(page.locator('[data-journey="head-details"] + [popover]')).toBeHidden();
}

const PHONES = [
	{ width: 360, height: 800 },
	{ width: 390, height: 844 }
];
const WIDTHS = [...PHONES, { width: 1280, height: 900 }];

test('the drawer header is two rows on a phone and one at 1280px, nothing overlaps, and the provider popover fits', async ({ page }) => {
	await open(page, PHONES[0]);
	for (const viewport of PHONES) {
		const w = viewport.width;
		await test.step(`${viewport.width}px`, async () => {
			await resize(page, viewport);
			await checkLayout(page, w);

			const pill = page.locator('[data-journey="head-details"]');
			await expect(page.locator('[data-journey="header"]').getByRole('button', { name: /, 28%$/ })).toBeVisible();
			await expect(pill.getByTestId('provider-pill-model')).toHaveCount(0);
			await expect(page.locator('[data-journey="header"] .tsub')).toContainText('workbench');
			await checkQuickToggles(page);
			await checkQuickLabels(page, false);
			await checkLayout(page, w);
			await shoot(page, `drawer-header-${w}.png`);

			await page.locator('[data-journey="head-details"]').click();
			const panel = page.locator('.metapop');
			await expect(panel).toBeVisible();
			await expect(panel.getByTestId('context-meter')).toContainText('280k / 1M · 28%');
			await expect(panel).toContainText('claude-opus-5-5[1m]');
			await checkPanel(page, w);
			await shoot(page, `drawer-header-${w}-details.png`, '[data-journey="head-details"] + [popover]');
			await shutDetails(page);
		});
	}
	await test.step('1280px: header and toolbar are one row each, the pill spelled out', async () => {
		await resize(page, { width: 1280, height: 900 });
		await checkLayout(page, 1280);

		const pill = page.locator('[data-journey="head-details"]');
		await expect(pill.getByTestId('provider-pill-model')).toHaveText('opus-5-5[1m] · high');
		await expect(pill.getByTestId('provider-pill-context')).toHaveText('28%');
		await expect(pill.getByTestId('provider-pill-cost')).toHaveText('Σ30.2M');
		await checkQuickToggles(page);
		await checkQuickLabels(page, true);
		await expect(page.locator('[data-journey="header"] .tsub')).toContainText('feature/a-really-long');
		await shoot(page, 'drawer-header-1280.png');

		const header = page.locator('[data-journey="header"]');
		await expect(header.getByLabel('Pin session')).toHaveCount(0);
		await header.locator('[data-journey="actions"]').click();
		await expect(page.getByRole('menuitemcheckbox', { name: 'Pin session' })).toBeVisible();
		await expect(page.getByRole('menuitem', { name: 'Labels' })).toBeVisible();
		await expect(page.getByRole('menuitem', { name: 'Archive' })).toBeVisible();
		await header.locator('[data-journey="actions"]').click();

		await pill.click();
		await checkPanel(page, 1280);
		await shoot(page, 'drawer-header-1280-details.png', '[data-journey="head-details"] + [popover]');
	});
});

test('a nearly empty window still draws a readable meter, and a long model option never scrolls the popover sideways', async ({ page }) => {
	await open(page, PHONES[0], FRESH);
	for (const viewport of PHONES) {
		const w = viewport.width;
		await test.step(`${viewport.width}px`, async () => {
			await resize(page, viewport);
			const pill = page.locator('[data-journey="head-details"]');
			await expect(page.locator('[data-journey="header"]').getByRole('button', { name: /, 3%$/ })).toBeVisible();
			const shown = await pill.locator('.glass .ink').evaluate((el) => {
				const cut = /inset\(([\d.]+)%/.exec(getComputedStyle(el).clipPath);
				return 100 - Number(cut?.[1]);
			});
			expect(shown, 'coloured part of the logo').toBeCloseTo(14.75, 1);
			await pill.click();
			const bar = page.locator('.metapop [data-testid="context-meter"] [data-tsu="Progress"]');
			await expect(bar).toBeVisible();
			const fill = await bar.evaluate((el) => {
				const track = el.getBoundingClientRect();
				const b = (el.querySelector('.bar') as HTMLElement).getBoundingClientRect();
				return { track: track.height, shown: Math.min(b.right, track.right) - track.left };
			});
			expect(fill.track, 'track height').toBeGreaterThanOrEqual(5);
			expect(fill.shown, 'visible fill').toBeGreaterThanOrEqual(4);
			await checkPanel(page, w);
			await shoot(page, `drawer-header-${w}-fresh-details.png`, '[data-journey="head-details"] + [popover]');
			await shutDetails(page);
		});
	}
	await test.step('a long model option', async () => {
		await resize(page, WIDTHS[0]);
		await visit(page, `/sessions/${codex.id}`);
		await waitForDrawerOpen(page);
		await expect(page.locator('[data-journey="header"]')).toContainText(CODEX);
		for (const viewport of WIDTHS) {
			await test.step(`${viewport.width}px`, async () => {
				await resize(page, viewport);
				await page.locator('[data-journey="head-details"]').click();
				const panel = page.locator('[data-journey="head-details"] + [popover]');
				await expect(panel).toBeVisible();
				await panel.getByTestId('details-model').getByRole('button').first().click();
				const picker = panel.locator('#drawer-details-model');
				await expect(picker).toBeVisible();
				await picker.evaluate((el) => {
					const select = el instanceof HTMLSelectElement ? el : el.querySelector('select');
					if (!select) throw new Error('no select');
					const o = new Option('GPT-6.2-Sol — needs codex ≥ 0.166.0, catalog is 0.150.0', 'gpt-6.2-sol-long');
					select.add(o);
					select.value = o.value;
					select.dispatchEvent(new Event('change', { bubbles: true }));
				});
				const spill = await panel.evaluate((el) => {
					const bad = [el, ...el.querySelectorAll<HTMLElement>('*')].filter(
						(n) => n.scrollWidth - n.clientWidth > 1 && ['auto', 'scroll'].includes(getComputedStyle(n).overflowX)
					);
					const r = el.getBoundingClientRect();
					const out = [...el.querySelectorAll<HTMLElement>('*')].filter((n) => n.getBoundingClientRect().right > r.right + 1);
					return { scroll: bad.map((n) => n.className.toString()), out: out.map((n) => n.className.toString()) };
				});
				expect(spill.scroll, 'nothing in the popover scrolls sideways').toEqual([]);
				expect(spill.out, 'nothing sticks out of the popover').toEqual([]);
				await page.screenshot({ path: test.info().outputPath(`popover-model-edit-${viewport.width}.png`) });
				await shutDetails(page);
			});
		}
	});
});

test('a wide drawer labels every toolbar control', async ({ page }) => {
	await open(page, { width: 1920, height: 900 }, PANELS, { plugins: ['yubisashi'], drawer: 1600 });
	await expect(panelButtons(page)).toHaveCount(2);
	const host = await page.locator('.tbhost').evaluate((el) => el.clientWidth);
	expect(host, 'drawer width').toBeGreaterThan(1300);
	await checkQuickLabels(page, true);
	for (const b of await panelButtons(page).all()) await expect(b.locator('.plbl')).toBeVisible();
	await expect(page.locator('.tbhost .autolbl')).toBeVisible();
	await expect(page.locator('.tbhost [data-journey="filter-menu"] .wide')).toBeVisible();
	await expect(page.locator('.tbhost [data-journey="session-context"] .wide')).toBeVisible();
	await checkToolbarFits(page);
	await shoot(page, 'drawer-toolbar-wide.png');
});

test('two panels are two toggles and no Panels menu', async ({ page }) => {
	await open(page, WIDTHS[0], PANELS, { plugins: ['yubisashi'] });
	for (const viewport of WIDTHS) {
		const w = viewport.width;
		const wide = w >= 1280;
		await test.step(`${viewport.width}px`, async () => {
			await resize(page, viewport);
			const buttons = panelButtons(page);
			await expect(buttons).toHaveCount(2);
			await expect(page.locator('.tbhost [data-journey="panels"]')).toHaveCount(0);
			const term = page.getByRole('button', { name: 'Terminal', exact: true });
			const plug = page.getByRole('button', { name: 'yubisashi', exact: true });
			await expect(term).toHaveAttribute('data-journey', 'terminal');
			await expect(plug).toHaveAttribute('data-plugin', 'yubisashi');
			for (const b of [term, plug]) {
				await expect(b).toBeVisible();
				await expect(b.locator('svg[data-tsu="Icon"]')).toBeVisible();
				if (wide) await expect(b.locator('.plbl')).toBeVisible();
				else await expect(b.locator('.plbl')).toBeHidden();
			}
			await checkQuickLabels(page, wide);
			await checkToolbarFits(page);
			await shoot(page, `drawer-toolbar-2-panels-${w}.png`);
			await expect(term).toHaveAttribute('aria-pressed', 'false');
			await term.click();
			await expect(term).toHaveAttribute('aria-pressed', 'true');
			await term.click();
			await expect(term).toHaveAttribute('aria-pressed', 'false');
		});
	}
});

test('three panels are two toggles plus a Panels menu with the third', async ({ page }) => {
	await open(page, WIDTHS[0], PANELS, { plugins: ['yubisashi', 'ghreview'] });
	for (const viewport of WIDTHS) {
		const w = viewport.width;
		const wide = w >= 1280;
		await test.step(`${viewport.width}px`, async () => {
			await resize(page, viewport);
			const buttons = panelButtons(page);
			await expect(buttons).toHaveCount(2);
			await expect(buttons.nth(0)).toHaveAttribute('data-journey', 'terminal');
			await expect(buttons.nth(1)).toHaveAttribute('data-plugin', 'yubisashi');
			await expect(page.locator('.tbhost [data-plugin="ghreview"]').filter({ visible: true })).toHaveCount(0);
			await checkQuickLabels(page, wide);
			await checkToolbarFits(page);
			await shoot(page, `drawer-toolbar-3-panels-${w}.png`);
			const menu = page.locator('.tbhost [data-journey="panels"]');
			await expect(menu).toBeVisible();
			await menu.click();
			const third = page.getByRole('menuitemcheckbox', { name: 'ghreview' });
			await expect(third).toBeVisible();
			await expect(third).toHaveAttribute('data-plugin', 'ghreview');
			await expect(page.getByRole('menuitemcheckbox')).toHaveCount(1);
			await menu.click();
			await expect(third).toBeHidden();
		});
	}
});
