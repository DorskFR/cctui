import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const MACHINE = session(0);

async function stub(page: Page) {
	await stubApi(page, [MACHINE]);
	await page.route(
		(url) => url.pathname === '/api/v1/machines/resources',
		(route) =>
			route.fulfill({
				json: [
					{
						machine_id: MACHINE.machine_id,
						name: MACHINE.machine_name,
						display_name: MACHINE.machine_name,
						hue: null,
						liveness: 'online',
						last_seen_at: MACHINE.last_heartbeat,
						resources: null,
						updated_at: null
					}
				]
			})
	);
}

const dialog = (page: Page) => page.locator('dialog[open]').first();
const prompt = (page: Page) => dialog(page).getByPlaceholder(/^Initial prompt/);

test.beforeEach(({ page }) => stub(page));

test('the manifest declares a share target the /share route receives', async ({ request }) => {
	const res = await request.get('/manifest.webmanifest');
	const manifest = (await res.json()) as {
		share_target: { action: string; method: string; enctype: string; params: Record<string, unknown> };
	};
	expect(manifest.share_target).toMatchObject({
		action: '/share',
		method: 'POST',
		enctype: 'multipart/form-data',
		params: { title: 'title', text: 'text', url: 'url' }
	});
});

test('a shared link and text open a new-session draft with them as the prompt', async ({ page }) => {
	const q = new URLSearchParams({
		title: 'Flaky test',
		text: 'Look at this failure https://ci.example.test/run/42',
		url: 'https://ci.example.test/run/42'
	});
	await page.goto(`/share?${q}`);
	await expect(prompt(page)).toHaveValue('Flaky test\n\nLook at this failure https://ci.example.test/run/42');
});

test('files the service worker stashed are attached to the draft once', async ({ page }) => {
	await page.goto('/sessions');
	await page.evaluate(async () => {
		const cache = await caches.open('cctui-share');
		await cache.put(
			'/__share/abc123/0',
			new Response('shared notes', {
				headers: { 'content-type': 'text/plain', 'x-share-name': encodeURIComponent('notes.txt') }
			})
		);
	});

	await page.goto('/share?text=Summarise%20this&files=abc123');
	await expect(prompt(page)).toHaveValue('Summarise this');
	await expect(dialog(page).getByText('notes.txt')).toBeVisible();
	expect(await page.evaluate(() => caches.has('cctui-share'))).toBe(false);
});

test('a share the server bounced explains it was lost instead of opening an empty draft', async ({ page }) => {
	await page.goto('/share?lost=1');
	await expect(page.getByText("This share didn't reach cctui")).toBeVisible();
	await expect(page.locator('dialog[open]')).toHaveCount(0);
	await page.getByRole('button', { name: 'Go to sessions' }).click();
	await expect(page).toHaveURL(/\/sessions$/);
});
