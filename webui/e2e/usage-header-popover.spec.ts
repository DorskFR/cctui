import { expect, test, type Page } from '@playwright/test';
import type { AccountUsageEntry } from '@bindings/AccountUsageEntry';
import { session, stubApi, watch } from './tiles.fixture';

const LONG_NAME = 'platform-engineering-shared-subscription';
const inHours = (h: number) => new Date(Date.now() + h * 3_600_000).toISOString();

const entry = (id: string, name: string, resets: number, expiresInHours: number): AccountUsageEntry => ({
	account: `acct-${id}`,
	account_name: name,
	account_emoji: null,
	header_pin: true,
	account_id: `p-${id}`,
	provider: 'anthropic',
	usage: null,
	windows: [
		{ key: 'session', kind: 'session', label: '5h', utilization: 100, resets_at: inHours(2) },
		{ key: 'weekly_all', kind: 'weekly_all', label: '7d', utilization: 58, resets_at: inHours(70) }
	],
	age_secs: 0,
	limit_reset: null,
	limit_resets: [
		{
			kind: 'claude',
			id: `grant-${id}`,
			title: 'Usage reset',
			restores: ['five_hour', 'seven_day'],
			expires_at: inHours(expiresInHours),
			resets_left: resets,
			requires_limit: false,
			usable: true,
			unusable_reason: null
		}
	]
});

async function openPopover(page: Page, trigger: string) {
	await stubApi(page, [session(0)], { settings: { limitResetWarnDays: 7 } });
	const usage = [entry('long', LONG_NAME, 12, 5 * 24 + 13.5), entry('short', 'personal', 3, 94 * 24)];
	await page.route('**/api/v1/accounts/usage', (route) => route.fulfill({ json: usage }));
	await page.goto('/sessions?view=list');
	await page.locator(trigger).click();
	const panel = page.locator('header.hd .pop-panel:popover-open');
	await expect(panel.locator('[data-reset-soon]')).toHaveText(['12 · 5d', '3']);
	await page.evaluate(() => document.fonts.ready);
	await panel.evaluate((el) => Promise.all(el.getAnimations().map((a) => a.finished)));
	return panel;
}

for (const { width, height, trigger } of [
	{ width: 1680, height: 1034, trigger: 'header.hd .gauge' },
	{ width: 390, height: 844, trigger: 'header.hd .narrow .status' }
]) {
	test(`at ${width}px a long reset badge leaves the name and the readings readable`, async ({
		page
	}, info) => {
		const errors = watch(page);
		await page.setViewportSize({ width, height });
		const panel = await openPopover(page, trigger);
		await page.screenshot({ path: info.outputPath(`usage-popover-${width}.png`) });

		const rows = await panel.locator('li:has([data-reset-soon])').evaluateAll((els) =>
			els.map((li) => {
				const rect = (el: Element | Range) => {
					const { left, right, top, bottom } = el.getBoundingClientRect();
					return { left, right, top, bottom };
				};
				const badgeText = document.createRange();
				badgeText.selectNodeContents(li.querySelector('[data-reset-soon]')!);
				const name = li.querySelector('[data-tsu="Text"]') as HTMLElement;
				return {
					row: rect(li),
					badge: rect(li.querySelector('[data-reset-soon]')!),
					badgeText: rect(badgeText),
					readings: [...li.querySelectorAll('.reading')].map(rect),
					name: { ...rect(name), text: name.textContent, clipped: name.scrollWidth > name.clientWidth }
				};
			})
		);
		expect(rows.map((r) => r.name.text)).toEqual([LONG_NAME, 'personal']);
		for (const { row, badge, badgeText, readings, name } of rows) {
			expect(readings).toHaveLength(2);
			for (const box of [...readings, name]) {
				const apart =
					badge.right <= box.left ||
					box.right <= badge.left ||
					badge.bottom <= box.top ||
					box.bottom <= badge.top;
				expect(apart, `${name.text}: the badge covers nothing`).toBe(true);
			}
			for (const r of readings) {
				expect(name.right, `${name.text}: the name stops before the readings`).toBeLessThanOrEqual(r.left);
				expect(r.right, `${name.text}: readings stay in the row`).toBeLessThanOrEqual(row.right + 0.5);
			}
			expect.soft(badgeText.left, `${name.text}: badge text starts in its pill`).toBeGreaterThanOrEqual(badge.left);
			expect.soft(badgeText.right, `${name.text}: badge text ends in its pill`).toBeLessThanOrEqual(badge.right);
			expect(badge.right).toBeLessThanOrEqual(row.right + 0.5);
			const middle = (box: { top: number; bottom: number }) => (box.top + box.bottom) / 2;
			for (const box of [badge, ...readings])
				expect(Math.abs(middle(box) - middle(name)), `${name.text}: one line`).toBeLessThan(5);
			expect(name.right - name.left, `${name.text}: useful name width`).toBeGreaterThanOrEqual(40);
		}
		expect(rows[0].name.clipped, 'the long name is cut with an ellipsis').toBe(true);
		expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(width);
		expect(errors).toEqual([]);
	});
}
