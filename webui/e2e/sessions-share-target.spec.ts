import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const MACHINE = { ...session(0), adapter_id: 'claude-code' };
const PINNED = { ...session(5), adapter_id: 'claude-code', name: 'pinned one', pinned: true };
const NO_FILES = { ...session(2), name: 'takes no files', adapter_id: 'plain' };

async function stub(page: Page) {
	await stubApi(page, [MACHINE, NO_FILES, PINNED]);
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
const newSession = (page: Page) => page.getByRole('main').getByRole('button', { name: 'New session' }).click();
const field = (page: Page) => page.getByRole('textbox', { name: /message/i }).first();

const stashed = (page: Page) => page.evaluate(async () => (await (await caches.open('cctui-share')).keys()).length);

async function stash(page: Page, id: string, target?: string) {
	await page.goto('/sessions');
	await page.evaluate(async ([key, target]) => {
		const cache = await caches.open('cctui-share');
		await cache.put(
			`/__share/${key}/0`,
			new Response('shared notes', {
				headers: { 'content-type': 'text/plain', 'x-share-name': encodeURIComponent('notes.txt') }
			})
		);
		if (target) await cache.put(`/__share/${key}/target`, new Response(target));
	}, [id, target] as const);
}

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
	await newSession(page);
	await expect(prompt(page)).toHaveValue('Flaky test\n\nLook at this failure https://ci.example.test/run/42');
});

test('files the service worker stashed are attached to the draft once', async ({ page }) => {
	await stash(page, 'abc123');
	await page.goto('/share?text=Summarise%20this&files=abc123');
	await newSession(page);
	await expect(prompt(page)).toHaveValue('Summarise this');
	await expect(dialog(page).getByText('notes.txt')).toBeVisible();
});

test('a share the server bounced explains it was lost instead of opening an empty draft', async ({ page }) => {
	await page.goto('/share?lost=1');
	await expect(page.getByText("This share didn't reach cctui")).toBeVisible();
	await expect(page.locator('dialog[open]')).toHaveCount(0);
	await page.getByRole('button', { name: 'Go to sessions' }).click();
	await expect(page).toHaveURL(/\/sessions$/);
});

test('a share goes into the message field of the picked session and is not sent', async ({ page }) => {
	const posts: string[] = [];
	page.on('request', (r) => r.method() === 'POST' && posts.push(new URL(r.url()).pathname));
	await stash(page, 'abc124');
	await page.goto('/share?text=Look%20at%20this&files=abc124');
	const rows = page.locator('[data-session]');
	await expect(page.getByText('notes.txt')).toBeVisible();
	await page.reload();
	await expect(page.getByText('notes.txt')).toBeVisible();
	await expect(rows.first()).toContainText('pinned one');
	await expect(page.locator(`[data-session="${NO_FILES.id}"]`)).toBeDisabled();
	await rows.filter({ hasText: MACHINE.name }).click();
	await expect(page).toHaveURL(new RegExp(`/sessions/${MACHINE.id}$`));
	await expect(field(page)).toHaveValue(/Look at this\s+\[notes\.txt\]/);
	expect(await stashed(page)).toBe(0);
	expect(posts.filter((p) => /message|input|attach/.test(p))).toEqual([]);
});

test('a session chosen in the share menu opens at once with the share in its field', async ({ page }) => {
	await stash(page, 'abc125', MACHINE.id);
	await page.goto('/share?text=Hello&files=abc125');
	await expect(page).toHaveURL(new RegExp(`/sessions/${MACHINE.id}$`));
	await expect(field(page)).toHaveValue(/^Hello\s+\[notes\.txt\]$/);
});

test('a link of another site cannot choose the session', async ({ page }) => {
	await page.goto(`/share?text=Hello&target=${MACHINE.id}`);
	await expect(page.getByRole('heading', { name: 'Share to a session' })).toBeVisible();
	await expect(page.getByText('Hello')).toBeVisible();
	await expect(page).toHaveURL(/\/share\?/);
});

test('a session that is gone leads to the list, with the share still there', async ({ page }) => {
	await stash(page, 'abc126', '00000000-dead');
	await page.goto('/share?text=Hello&files=abc126');
	await expect(page.getByText('That session is closed')).toBeVisible();
	await expect(page.getByText('notes.txt')).toBeVisible();
	expect(await stashed(page)).toBe(2);
});

test('a second file of the same name joins the first', async ({ page }) => {
	for (const id of ['abc127', 'abc128']) {
		await stash(page, id, MACHINE.id);
		await page.goto(`/share?files=${id}`);
		await expect(page).toHaveURL(new RegExp(`/sessions/${MACHINE.id}$`));
	}
	await expect(field(page)).toHaveValue('[notes.txt] [notes-2.txt]');
});

test('a photo over the size limit arrives smaller', async ({ page }) => {
	await page.goto('/sessions');
	await page.evaluate(async (target) => {
		const canvas = new OffscreenCanvas(2200, 1600);
		const g = canvas.getContext('2d')!;
		const noise = g.createImageData(2200, 1600);
		for (let i = 0; i < noise.data.length; i += 65536) crypto.getRandomValues(noise.data.subarray(i, i + 65536));
		for (let i = 3; i < noise.data.length; i += 4) noise.data[i] = 255;
		g.putImageData(noise, 0, 0);
		const cache = await caches.open('cctui-share');
		const headers = { 'content-type': 'image/png', 'x-share-name': 'photo.png' };
		await cache.put('/__share/abc129/0', new Response(await canvas.convertToBlob(), { headers }));
		await cache.put('/__share/abc129/target', new Response(target));
	}, MACHINE.id);
	await page.goto('/share?files=abc129');
	await expect(field(page)).toHaveValue('[photo.jpg]', { timeout: 20_000 });
});

test('tells a native shell which sessions to offer', async ({ page }) => {
	await page.addInitScript(() => {
		window.addEventListener('cctui:share-targets', (e) => {
			(window as unknown as { offered: unknown }).offered = (e as CustomEvent).detail;
		});
	});
	await page.goto('/sessions');
	await expect
		.poll(() => page.evaluate(() => (window as unknown as { offered?: { name: string }[] }).offered?.map((t) => t.name)))
		.toEqual(['pinned one', 'session 0', 'takes no files']);
});
