import { expect, test, type Page } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';

const part = (page: Page, id: string) => page.locator(`[data-hmm] [data-id="${id}"]`);

test.use({ viewport: { width: 1440, height: 900 } });

for (const mod of ['Control', 'Meta'])
	test(`${mod}+Enter reviews in the feedback panel and sends in the composer`, async ({ page }) => {
		const posts: string[] = [];
		await page.addInitScript(() => {
			Object.defineProperty(window, 'CCTUI_CONFIG', {
				value: { feedback: { endpoint: 'https://feedback.test' } },
				writable: false
			});
		});
		await stubDrawer(page);
		await page.route('https://feedback.test/**', (route) => route.fulfill({ json: {} }));
		page.on('request', (request) => {
			if (request.method() === 'POST' && request.url().includes('/api/v1/sessions/')) posts.push(request.postData() ?? '');
		});
		await page.goto('/sessions');
		await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
		const composer = page.locator('[data-journey="composer"] textarea').first();
		await composer.fill('from the composer');

		await part(page, 'launcher').click();
		await part(page, 'comment').fill('from the feedback panel');
		await page.keyboard.press(`${mod}+Enter`);
		await expect(part(page, 'said')).toBeVisible();
		await expect(composer).toHaveValue('from the composer');
		expect(posts.filter((body) => body.includes('from the'))).toEqual([]);

		await page.keyboard.press('Escape');
		await composer.focus();
		await page.keyboard.press(`${mod}+Enter`);
		await expect.poll(() => posts.filter((body) => body.includes('from the composer')).length).toBe(1);
	});
