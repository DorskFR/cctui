import { expect, test } from '@playwright/test';
import { ACCT, crumbs, stub } from './account-page.fixture';

const SHOTS = process.env.ACCOUNT_PAGE_SHOTS;

test.describe('account page', () => {
	test('the gear opens the provider page and the breadcrumb walks back up', async ({ page }) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await stub(page);
		await page.goto('/accounts', { waitUntil: 'domcontentloaded' });
		const card = page.locator('main article.acct').first();
		await expect(card).toBeVisible({ timeout: 30_000 });

		await card.getByRole('button', { name: 'Edit provider' }).first().click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude`);
		await expect(crumbs(page)).toContainText(/Accounts.*alpha.*Claude/);
		await expect(page.locator('#provider-settings')).toBeVisible();
		await expect(page.getByRole('tab')).toHaveCount(0);
		await expect(page.locator('main')).not.toContainText('Codex');
		await expect(page.locator('[data-journey="account-summary-env"]')).toHaveCount(0);

		await crumbs(page).getByRole('link', { name: 'alpha' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);
		await expect(page.locator('[data-journey="account-provider-row"]')).toHaveCount(2);

		await page.goBack();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude`);
		await page.goForward();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);

		await page.getByRole('link', { name: 'Open Codex' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-codex`);
		await expect(crumbs(page)).toContainText(/alpha.*Codex/);

		await crumbs(page).getByRole('link', { name: 'Accounts' }).click();
		await expect(page).toHaveURL('/accounts');
	});

	test('deep links land on the tab and picking a tab updates the URL', async ({ page }) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await stub(page);
		await page.goto(`/accounts/${ACCT}/providers/p-claude/aliases`, { waitUntil: 'domcontentloaded' });
		const settings = page.locator('#provider-settings');
		await expect(settings).toBeVisible({ timeout: 30_000 });
		await expect(settings.locator('[aria-current="page"], .active').first()).toContainText('Aliases');

		await settings.getByRole('button', { name: 'Limits', exact: true }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude/limits`);
	});

	test('the old provider query forwards to the provider page', async ({ page }) => {
		await stub(page);
		await page.goto(`/accounts/${ACCT}?provider=p-codex&page=resets`, { waitUntil: 'domcontentloaded' });
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-codex/resets`, { timeout: 30_000 });
		await expect(crumbs(page)).toContainText(/alpha.*Codex/);
	});

	test('provider rows span the panel: header and bars on its left padding, chevron on its right', async ({ page }) => {
		await page.setViewportSize({ width: 1680, height: 1000 });
		await stub(page);
		await page.goto(`/accounts/${ACCT}`, { waitUntil: 'domcontentloaded' });
		const rows = page.locator('[data-journey="account-provider-row"]');
		await expect(rows).toHaveCount(2, { timeout: 30_000 });
		await expect(rows.first().locator('.bars')).toBeVisible();
		const boxes = await rows.evaluateAll((els) =>
			els.map((row) => {
				const box = (el: Element | null) => {
					const r = el!.getBoundingClientRect();
					return { left: r.left, right: r.right, width: r.width };
				};
				const pad = Number.parseFloat(getComputedStyle(row).paddingLeft);
				return {
					pad,
					panel: box(row.closest('[data-setting-group]')),
					row: box(row),
					link: box(row.querySelector('a')),
					chev: box(row.querySelector('a > :last-child')),
					bars: box(row.querySelector('.bars'))
				};
			})
		);
		const dump = JSON.stringify(boxes);
		for (const b of boxes) {
			expect(b.panel.width, dump).toBeGreaterThanOrEqual(1100);
			expect(Math.abs(b.row.left - b.panel.left), dump).toBeLessThanOrEqual(1);
			expect(Math.abs(b.row.right - b.panel.right), dump).toBeLessThanOrEqual(1);
			const inner = { left: b.row.left + b.pad, right: b.row.right - b.pad };
			expect(Math.abs(b.link.left - inner.left), dump).toBeLessThanOrEqual(1);
			expect(Math.abs(b.link.right - inner.right), dump).toBeLessThanOrEqual(1);
			expect(Math.abs(b.chev.right - inner.right), dump).toBeLessThanOrEqual(1);
			expect(Math.abs(b.bars.left - inner.left), dump).toBeLessThanOrEqual(1);
			expect(b.bars.width, dump).toBeGreaterThanOrEqual((inner.right - inner.left) * 0.9);
		}
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/account-1680.png`, fullPage: true });
	});

	test('a user the account is shared with gets no way to its page, and a direct link goes back to Accounts', async ({
		page
	}) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await stub(page, { userId: 'u2' });
		await page.goto('/accounts', { waitUntil: 'domcontentloaded' });
		const card = page.locator('main article.acct').first();
		await expect(card).toBeVisible({ timeout: 30_000 });
		await expect(card.locator('[data-journey="account-menu"]')).toHaveCount(0);
		await expect(card.locator(`a[href="/accounts/${ACCT}"]`)).toHaveCount(0);
		await card.locator('header').click();
		await expect(page).toHaveURL('/accounts');

		await page.goto(`/accounts/${ACCT}`, { waitUntil: 'domcontentloaded' });
		await expect(page).toHaveURL('/accounts', { timeout: 30_000 });
		await expect(page.locator('[data-journey="account-provider-row"]')).toHaveCount(0);
	});

	test('the owner still reaches the account page from the card menu', async ({ page }) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await stub(page);
		await page.goto('/accounts', { waitUntil: 'domcontentloaded' });
		const card = page.locator('main article.acct').first();
		await expect(card).toBeVisible({ timeout: 30_000 });
		await card.locator('[data-journey="account-menu"]').getByRole('button').click();
		await page.getByRole('menuitem', { name: 'Edit', exact: true }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);
		await expect(page.locator('[data-journey="account-provider-row"]')).toHaveCount(2);
	});

	test('the account page summarises the account in at most two phone screens', async ({ page }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		await stub(page);
		await page.goto(`/accounts/${ACCT}`, { waitUntil: 'domcontentloaded' });
		await expect(page.locator('[data-journey="account-provider-row"]')).toHaveCount(2, { timeout: 30_000 });
		await expect(page.locator('[data-journey="account-summary-env"]')).toContainText('2 variable');
		await expect(page.locator('[data-journey="account-summary-guard"]')).toContainText('On, 1 rule');
		await expect(page.locator('[data-journey="account-summary-tokens"]')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Delete account' })).toBeVisible();
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/account-390.png`, fullPage: true });

		const m = await page.evaluate(() => {
			const doc = document.scrollingElement ?? document.documentElement;
			const main = document.querySelector('main.content') as HTMLElement;
			return { h: Math.max(main.scrollHeight, doc.scrollHeight), w: doc.scrollWidth, winH: window.innerHeight };
		});
		console.log('account page at 390px', JSON.stringify(m));
		expect(m.h).toBeLessThanOrEqual(2 * m.winH);
		expect(m.w).toBeLessThanOrEqual(390);

		await expect(page.locator('[data-journey="account-summary-env"]').getByRole('link')).toHaveAttribute(
			'href',
			`/accounts/${ACCT}/env`
		);
		await page.getByRole('link', { name: 'Open Claude' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude`);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/provider-390.png`, fullPage: true });
	});
});
