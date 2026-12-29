import { expect, test, type Locator, type Page } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const SESSIONS = [session(0)];
const MOBILE = { width: 390, height: 844 };
const LONG = `Read-aloud fixture. ${'We decided to ship the fix in release 0.33 and close the ticket next. '.repeat(20)}`;

function silentWav(seconds: number): Buffer {
	const rate = 8000;
	const data = rate * seconds * 2;
	const b = Buffer.alloc(44 + data);
	b.write('RIFF', 0);
	b.writeUInt32LE(36 + data, 4);
	b.write('WAVE', 8);
	b.write('fmt ', 12);
	b.writeUInt32LE(16, 16);
	b.writeUInt16LE(1, 20);
	b.writeUInt16LE(1, 22);
	b.writeUInt32LE(rate, 24);
	b.writeUInt32LE(rate * 2, 28);
	b.writeUInt16LE(2, 32);
	b.writeUInt16LE(16, 34);
	b.write('data', 36);
	b.writeUInt32LE(data, 40);
	return b;
}

async function openLongAnswer(page: Page, items: object[] = []): Promise<{ bodies: { summarize?: boolean }[]; line: Locator }> {
	await stubApi(page, SESSIONS, {
		conversation: () => [{ type: 'text', content: LONG, meta: false, ts: Date.now() - 60_000, seq: 0 }]
	});
	await page.route('**/api/v1/voice/config', (route) =>
		route.fulfill({
			json: {
				enabled: true,
				stt: true,
				tts: true,
				stt_model: 'parakeet',
				stt_language: null,
				tts_model: 'kokoro',
				tts_voice: 'af_heart',
				tts_format: 'opus',
				can_summarize: true
			}
		})
	);
	if (items.length)
		await page.route(`**/api/v1/sessions/${SESSIONS[0].id}/user-actions`, (r) =>
			r.fulfill({ json: { session_id: SESSIONS[0].id, items } })
		);
	const bodies: { summarize?: boolean }[] = [];
	const wav = silentWav(30);
	await page.route('**/api/v1/voice/speak', (route) => {
		bodies.push(route.request().postDataJSON());
		return route.fulfill({ body: wav, contentType: 'audio/wav' });
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	const line = page.locator('[data-journey="line"]', { hasText: 'Read-aloud fixture' });
	await expect(line).toBeVisible();
	return { bodies, line };
}

const modeTag = (line: Locator) => line.locator('.read-mode');

test('desktop: tap reads a summary, a second tap the full text, a long press the full text', async ({ page }) => {
	const errors = watch(page);
	const { bodies, line } = await openLongAnswer(page);
	const play = line.locator('.speak-btn');

	await line.hover();
	await expect(play).toHaveAttribute('title', /long-press/);
	await play.click();
	await expect.poll(() => bodies.length).toBe(1);
	expect(bodies[0].summarize).toBe(true);
	await expect(modeTag(line)).toHaveText('Summary');
	await expect(play).toHaveAttribute('data-read-mode', 'quick');

	await play.click();
	await expect.poll(() => bodies.length).toBe(2);
	expect(bodies[1].summarize).toBe(false);
	await expect(modeTag(line)).toHaveText('Full');

	await play.click();
	await expect(modeTag(line)).toHaveCount(0);
	expect(bodies).toHaveLength(2);

	await play.hover();
	await page.mouse.down();
	await expect.poll(() => bodies.length).toBe(3);
	await page.mouse.up();
	expect(bodies[2].summarize).toBe(false);
	await expect(modeTag(line)).toHaveText('Full');
	expect(bodies).toHaveLength(3);

	await expect(page.locator('.toaster-host .toast')).toHaveCount(0);
	expect(errors).toEqual([]);
});

test.describe('mobile', () => {
	test.use({ viewport: MOBILE, hasTouch: true });

	test('390px: tap reads a summary, a second tap the full text, a long press the full text', async ({ page }) => {
		const errors = watch(page);
		const { bodies, line } = await openLongAnswer(page);
		const play = line.locator('.speak-btn');

		await line.tap();
		await play.tap();
		await expect.poll(() => bodies.length).toBe(1);
		expect(bodies[0].summarize).toBe(true);
		await expect(modeTag(line)).toHaveText('Summary');

		await play.tap();
		await expect.poll(() => bodies.length).toBe(2);
		expect(bodies[1].summarize).toBe(false);
		await expect(modeTag(line)).toHaveText('Full');

		await play.tap();
		await expect(modeTag(line)).toHaveCount(0);

		await play.dispatchEvent('pointerdown', { pointerType: 'touch', isPrimary: true });
		await expect.poll(() => bodies.length).toBe(3);
		await play.dispatchEvent('pointerup', { pointerType: 'touch', isPrimary: true });
		expect(bodies[2].summarize).toBe(false);
		await expect(modeTag(line)).toHaveText('Full');

		await expect(page.locator('.toaster-host .toast')).toHaveCount(0);
		expect(errors).toEqual([]);
	});
});

test('the reading is stopped from any page, and inside an open sheet', async ({ page }) => {
	const { bodies, line } = await openLongAnswer(page);
	const stop = page.getByRole('button', { name: 'Stop reading', exact: true });
	const over = page.locator('[data-journey="voice-stop"]').getByRole('button');
	await expect(over).toHaveCount(0);
	await line.hover();
	await line.locator('.speak-btn').click();
	await expect(over).toBeInViewport({ ratio: 1 });
	await page.keyboard.press('Escape');
	await page.getByRole('link', { name: 'Usage' }).first().click();
	await expect(page).toHaveURL(/\/$/);
	await over.click();
	await expect(stop).toHaveCount(0);

	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await line.hover();
	await line.locator('.speak-btn').click();
	await expect(over).toBeVisible();
	await page.keyboard.press('Escape');
	await page.getByRole('button', { name: 'New session' }).first().click();
	const sheet = page.locator('dialog[open]');
	await sheet.getByRole('button', { name: 'Stop reading' }).click();
	await expect(sheet.getByRole('button', { name: 'Stop reading' })).toHaveCount(0);
	await expect(over).toHaveCount(0);
	await expect(sheet).toBeVisible();
	expect(bodies).toHaveLength(2);
});

test('390px: what stops the reading covers neither the message, nor the list above it, nor a permission', async ({ page }) => {
	await page.setViewportSize(MOBILE);
	let push = (_: object) => {};
	await page.routeWebSocket(/\/api\/v1\/ws(\?|$)/, (ws) => {
		push = (f) => ws.send(JSON.stringify(f));
		push({ type: 'prompts_synced' });
		ws.onMessage((m) => {
			const { type, session_id } = JSON.parse(String(m));
			if (type === 'subscribe') push({ type: 'prompts_replayed', session_id });
		});
	});
	const item = (id: string, title: string) => ({
		id, title, detail: null, kind: 'decision', blocking: false, status: 'open', note: null,
		created_at: new Date().toISOString(), resolved_at: null, resolved_by: null
	});
	const { line } = await openLongAnswer(page, [item('a', 'Read the plan'), item('b', 'Say when')]);
	await line.hover();
	await line.locator('.speak-btn').click();
	const stop = page.locator('[data-journey="voice-stop"]').getByRole('button');
	const clear = async (...others: Locator[]) => {
		for (const other of others)
			await expect
				.poll(async () => {
					const [a, b] = [(await stop.boundingBox())!, (await other.boundingBox())!];
					return a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y;
				}, String(other))
				.toBe(true);
	};
	const composer = page.locator('[data-journey="composer"]');
	await page.locator('[data-journey="message"]').first().fill('one\ntwo\nthree\nfour\nfive\nsix');
	const toggle = page.getByTestId('needs-you-toggle');
	await clear(composer, toggle);
	await toggle.click();
	await clear(composer, toggle, page.getByTestId('needs-you-dock'));
	await toggle.click();
	push({
		type: 'permission_request', session_id: SESSIONS[0].id, request_id: 'p', tool_name: 'Bash',
		description: 'Remove the build folder', input_preview: '{"command":"rm -r build"}'
	});
	const deny = page.getByRole('button', { name: 'Deny' });
	await deny.scrollIntoViewIfNeeded();
	await clear(composer, deny, page.getByRole('button', { name: 'Allow', exact: true }));
});
