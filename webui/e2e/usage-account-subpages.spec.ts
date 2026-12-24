import { expect, test, type Page } from '@playwright/test';
import { ACCT, crumbs, stub } from './account-page.fixture';

const SHOTS = process.env.ACCOUNT_PAGE_SHOTS;

const saveBar = (page: Page) => page.locator('[data-journey="save-bar"]');
const prompt = (page: Page) => page.getByRole('dialog').filter({ hasText: 'Discard unsaved changes?' });

async function openAccount(page: Page) {
	await stub(page);
	await page.goto(`/accounts/${ACCT}`, { waitUntil: 'domcontentloaded' });
	await expect(page.locator('[data-journey="account-summary-env"]')).toBeVisible({ timeout: 30_000 });
}

test.describe('account sub-pages', () => {
	test('from the account page: every sub-page and back, unsaved edits held by Back and by the pencil', async ({ page }) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await openAccount(page);

		await test.step('each summary row opens its own sub-page and the breadcrumb walks back', async () => {
			const rows = [
				{ journey: 'env', path: 'env', title: 'Environment' },
				{ journey: 'guard', path: 'guard', title: 'Tool guard' },
				{ journey: 'hooks', path: 'hooks', title: 'Hooks' },
				{ journey: 'tokens', path: 'tokens', title: 'Service tokens' }
			];
			for (const r of rows) {
				await page.locator(`[data-journey="account-summary-${r.journey}"]`).getByRole('link').click();
				await expect(page).toHaveURL(`/accounts/${ACCT}/${r.path}`);
				await expect(crumbs(page)).toContainText(new RegExp(`Accounts.*alpha.*${r.title}`));
				await expect(page.getByRole('heading', { level: 1, name: r.title })).toBeVisible();
				await expect(page.locator('[data-journey="account-provider-row"]')).toHaveCount(0);
				await expect(saveBar(page)).toHaveCount(0);

				await crumbs(page).getByRole('link', { name: 'alpha' }).click();
				await expect(page).toHaveURL(`/accounts/${ACCT}`);
			}
		});

		await test.step('closing the identity pencil over unsaved edits asks first', async () => {
			const pencil = page.getByRole('button', { name: 'Edit name and emoji' });
			await pencil.click();
			const name = page.getByRole('textbox', { name: 'Name' });
			await name.fill('renamed');
			await expect(saveBar(page)).toBeVisible();

			await pencil.click();
			await expect(prompt(page)).toBeVisible();
			await prompt(page).getByRole('button', { name: 'Keep editing' }).click();
			await expect(name).toHaveValue('renamed');

			await pencil.click();
			await prompt(page).getByRole('button', { name: 'Discard' }).click();
			await expect(name).toHaveCount(0);
			await expect(saveBar(page)).toHaveCount(0);
		});

		await test.step('the back button is held behind the same prompt', async () => {
			await page.locator('[data-journey="account-summary-guard"]').getByRole('link').click();
			await expect(page).toHaveURL(`/accounts/${ACCT}/guard`);
			const terms = page.locator('textarea').first();
			await expect(terms).toHaveValue('secret', { timeout: 30_000 });
			await terms.fill('changed');

			await page.evaluate(() => history.back());
			await expect(prompt(page)).toBeVisible();
			await expect(page).toHaveURL(`/accounts/${ACCT}/guard`);
			await prompt(page).getByRole('button', { name: 'Leave without saving' }).click();
			await expect(page).toHaveURL(`/accounts/${ACCT}`);
		});
	});

	test('sub-pages deep link and keep guard rules and hooks apart', async ({ page }) => {
		await stub(page);
		await page.goto(`/accounts/${ACCT}/guard`, { waitUntil: 'domcontentloaded' });
		await expect(page.locator('textarea').first()).toHaveValue('secret', { timeout: 30_000 });
		await expect(page.getByTestId('hook-policy-editor')).toHaveCount(0);

		await page.goto(`/accounts/${ACCT}/hooks`, { waitUntil: 'domcontentloaded' });
		await expect(page.getByTestId('hook-policy-editor')).toBeVisible({ timeout: 30_000 });
		await expect(page.locator('textarea')).toHaveCount(0);
	});

	test('one save bar appears on edit, saves the whole policy and then lets you leave', async ({ page }) => {
		const seen = await stub(page);
		await page.goto(`/accounts/${ACCT}/hooks`, { waitUntil: 'domcontentloaded' });
		await expect(page.getByTestId('hook-policy-editor')).toBeVisible({ timeout: 30_000 });
		await expect(saveBar(page)).toHaveCount(0);

		await page.getByRole('button', { name: 'Add hook' }).click();
		await page.getByRole('textbox', { name: 'Command' }).fill('/opt/guards/deny-rm.sh');
		await expect(saveBar(page)).toBeVisible();
		await expect(page.getByRole('button', { name: 'Save' })).toHaveCount(1);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/hooks-savebar.png`, fullPage: true });

		await saveBar(page).getByRole('button', { name: 'Save' }).click();
		await expect(saveBar(page)).toHaveCount(0);
		expect(seen.policyPuts).toHaveLength(1);
		expect(seen.policyPuts[0]).toMatchObject({
			terms: ['secret'],
			hooks: [{ event: 'PreToolUse', tool: 'shell', command: '/opt/guards/deny-rm.sh' }]
		});

		await crumbs(page).getByRole('link', { name: 'alpha' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);
		await expect(prompt(page)).toHaveCount(0);
	});

	test('leaving with unsaved changes asks first: stay keeps the edit, leave drops it', async ({ page }) => {
		await stub(page);
		await page.goto(`/accounts/${ACCT}/guard`, { waitUntil: 'domcontentloaded' });
		const terms = page.locator('textarea').first();
		await expect(terms).toHaveValue('secret', { timeout: 30_000 });
		await terms.fill('secret\nfalcon');
		await expect(saveBar(page)).toBeVisible();

		await crumbs(page).getByRole('link', { name: 'alpha' }).click();
		await expect(prompt(page)).toBeVisible();
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/unsaved-prompt.png` });
		await prompt(page).getByRole('button', { name: 'Keep editing' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/guard`);
		await expect(terms).toHaveValue('secret\nfalcon');

		await crumbs(page).getByRole('link', { name: 'alpha' }).click();
		await prompt(page).getByRole('button', { name: 'Leave without saving' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);
	});

	test('provider page: no save bar on load, tab changes keep the edit, Discard clears it', async ({ page }) => {
		await page.setViewportSize({ width: 1400, height: 1000 });
		await stub(page);
		await page.goto(`/accounts/${ACCT}/providers/p-claude/aliases`, { waitUntil: 'domcontentloaded' });
		const settings = page.locator('#provider-settings');
		await expect(settings).toBeVisible({ timeout: 30_000 });
		await expect(saveBar(page)).toHaveCount(0);

		await settings.getByRole('button', { name: 'Add alias' }).click();
		await settings.getByRole('textbox', { name: 'Alias name' }).last().fill('deep');
		await settings.getByRole('textbox', { name: 'Alias target model' }).last().fill('model-b');
		await expect(saveBar(page)).toContainText('1 unsaved change');

		await settings.getByRole('button', { name: 'Limits', exact: true }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/providers/p-claude/limits`);
		await expect(prompt(page)).toHaveCount(0);
		await expect(saveBar(page)).toBeVisible();

		await saveBar(page).getByRole('button', { name: 'Discard' }).click();
		await expect(saveBar(page)).toHaveCount(0);
		await crumbs(page).getByRole('link', { name: 'alpha' }).click();
		await expect(page).toHaveURL(`/accounts/${ACCT}`);
	});

	test('the summary rows are links even on a phone', async ({ page }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		await openAccount(page);
		await page.locator('[data-journey="account-summary-env"]').getByRole('link').click();
		await expect(page).toHaveURL(`/accounts/${ACCT}/env`);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/env-390.png`, fullPage: true });
		const w = await page.evaluate(() => (document.scrollingElement ?? document.documentElement).scrollWidth);
		expect(w).toBeLessThanOrEqual(390);
	});
});
