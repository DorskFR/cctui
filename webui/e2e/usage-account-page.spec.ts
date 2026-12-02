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
