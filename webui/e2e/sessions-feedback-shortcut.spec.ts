import { expect, test, type Page } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';

const part = (page: Page, id: string) => page.locator(`[data-hmm] [data-id="${id}"]`);

test.use({ viewport: { width: 1440, height: 900 } });

for (const mod of ['Control', 'Meta'])
	test(`${mod}+Enter reviews in the feedback panel and sends in the composer`, async ({ page }) => {
		await page.addInitScript(() => {
			Object.defineProperty(window, 'CCTUI_CONFIG', {
				value: { feedback: { endpoint: 'https://feedback.test' } },
				writable: false
			});
		});
		await stubDrawer(page);
		await page.route('https://feedback.test/**', (route) => route.fulfill({ json: {} }));
		await page.goto('/sessions');
		await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
		const composer = page.locator('[data-journey="composer"] textarea').first();
		const sent = page.getByRole('dialog', { name: 'Conversation' }).getByText('from the composer', { exact: true });
		await composer.fill('from the composer');

		// Tucked into the screen edge until it is hovered or focused.
		await part(page, 'launcher').focus();
		await page.keyboard.press('Enter');
		await part(page, 'comment').fill('from the feedback panel');
		await page.keyboard.press(`${mod}+Enter`);
		await expect(part(page, 'said')).toBeVisible();
		await expect(composer).toHaveValue('from the composer');

		await page.keyboard.press('Escape');
		await composer.focus();
		await page.keyboard.press(`${mod}+Enter`);
		await expect(composer).toHaveValue('');
		await expect(sent).toHaveCount(1);
	});
