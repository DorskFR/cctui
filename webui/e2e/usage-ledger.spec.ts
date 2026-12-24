import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SHOTS = process.env.LEDGER_SHOTS_DIR;
const HOUR = 3600_000;

const row = (account: 'personal' | 'work', window_key: string, ago: number, unused: number, idle = false) => ({
	account_id: account,
	account_name: account,
	account_emoji: account === 'personal' ? '🎃' : '💼',
	provider: 'anthropic',
	window_key,
	window_label: window_key,
	resets_at: new Date(Date.now() - ago * HOUR).toISOString(),
	final_utilization: 100 - unused,
	unused_pct: unused,
	unused_capacity_hours: (unused / 100) * (window_key === 'session' ? 5 : 168),
	amount_usd: null,
	sampling_gap: false,
	idle
});
const total = (account: string, window_key: string, mean: number | null, closes: number, idle: number) => ({
	account_id: account,
	account_name: account,
	window_key,
	closes,
	unused_pct_mean: mean,
	unused_capacity_hours: mean === null ? null : 12,
	idle_closes: idle
});
const LEDGER = {
	rows: [
		row('personal', 'session', 2, 38),
		row('work', 'session', 4, 100, true),
		row('personal', 'session', 7, 71),
		row('personal', 'weekly_all', 27, 6),
		row('personal', 'session', 30, 12)
	],
	totals: [total('personal', 'session', 40, 3, 0), total('personal', 'weekly_all', 6, 1, 0), total('work', 'session', null, 1, 1)]
};

async function open(page: Page, path: string, settings = {}) {
	await stubApi(page, [session(0)], { settings });
	await page.route('**/api/v1/accounts/usage/ledger*', (route) => route.fulfill({ json: LEDGER }));
	await page.goto(path);
}

for (const [width, scheme] of [[1440, 'dark'], [390, 'light']] as const) {
	test(`the overview lists every reset per account at ${width} px`, async ({ page }) => {
		await page.emulateMedia({ colorScheme: scheme });
		await page.setViewportSize({ width, height: 900 });
		await open(page, '/');
		const card = page.locator('[data-journey="quota-ledger"]');
		await expect(card.locator('tbody tr')).toHaveCount(5);
		await expect(card).toContainText('5h: 40% unused, 3 of 3 windows used');
		await expect(card).toContainText('5h: not used');
		await card.scrollIntoViewIfNeeded();
		if (SHOTS) await card.screenshot({ path: `${SHOTS}/ledger-${width}.png` });

		await card.getByRole('combobox', { name: 'Account' }).selectOption('personal');
		await card.getByRole('combobox', { name: 'Window' }).selectOption('weekly_all');
		await expect(card.locator('tbody tr')).toHaveCount(1);
		await expect(card.locator('tbody tr')).toContainText('6%');
		expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);
	});
}

test('the stats panel names what each account lost last, no average across them', async ({ page }) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await open(page, '/sessions', { statsDock: { enabled: true, side: 'left', width: 360 } });
	const list = page.locator('[data-journey="quota-losses"]');
	await expect(list.locator('li')).toHaveCount(1);
	await expect(list).toContainText('personal');
	await expect(list).toContainText('lost 6% of 7d');
	await list.scrollIntoViewIfNeeded();
	if (SHOTS) await page.locator('aside.dock').first().screenshot({ path: `${SHOTS}/losses.png` });
});

test('the overview and the panel show the same figures', async ({ page }) => {
	await page.setViewportSize({ width: 1440, height: 1500 });
	const at = { input: 1200, output: 340, cache_read: 56_000 };
	const settings = { statsDock: { enabled: true, side: 'left', width: 360 } };
	const stats = { total: 40, live: 2, needs_input: 1, archived: 30, today: 3, yesterday: 4, week: 12, month: 30 };
	const setup = async (path: string) => {
		await open(page, path, settings);
		await page.route(/sessions\/stats\/tokens/, (r) => r.fulfill({ json: { hour: at, today: at, day: at, week: at, month: at } }));
		await page.route(/sessions\/stats(\?|$)/, (r) => r.fulfill({ json: stats }));
		await page.reload();
		await expect(page.locator('[data-journey="tiles"]')).toContainText('40');
	};
	const tiles = () => page.locator('[data-journey="tile"]').allInnerTexts();
	await setup('/');
	const overview = await tiles();
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/overview.png` });
	await setup('/sessions');
	expect(await tiles()).toEqual(overview);
	await expect(page.locator('aside.dock').first()).toContainText('56k');
	if (SHOTS) await page.locator('aside.dock').first().screenshot({ path: `${SHOTS}/panel.png` });
});
