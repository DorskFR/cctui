import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { nameForVoice, stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--js-flags=--liftoff-only'] }
});
test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

/** A call with the session that is open, both sockets in the test's hands. */
async function call(page: Page) {
	await stubDrawer(page, { turns: 3 });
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
				tts_format: 'opus'
			}
		})
	);
	await page.route('**/api/v1/settings', (r) => r.fulfill({ json: { data: { voice: { mode: 'voice' } } } }));
	const typed: { session_id: string; content: string }[] = [];
	const voice: { type: string }[] = [];
	let main: WebSocketRoute | undefined;
	let speech: WebSocketRoute | undefined;
	await page.routeWebSocket(/\/ws(\?|$)/, (ws) => {
		main = ws;
		ws.onMessage((m) => {
			const msg = JSON.parse(String(m));
			if (msg.type === 'message') typed.push(msg);
		});
	});
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		speech = ws;
		ws.onMessage((m) => {
			if (typeof m === 'string') voice.push(JSON.parse(m));
		});
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	const composer = page.locator('[data-journey="composer"]');
	const field = composer.locator('.field');
	const before = (await field.boundingBox())!;
	await composer.locator('[data-journey="voice-controls"] > button').first().click();
	await nameForVoice(page, 'Work');
	const bar = composer.locator('[data-journey="voice-live"]');
	await expect(bar).toContainText('Listening', { timeout: 30_000 });
	return {
		composer,
		field,
		bar,
		before,
		typed,
		voice,
		tell: (msg: object) => speech?.send(JSON.stringify(msg)),
		stream: (session_id: string, data: object) => main?.send(JSON.stringify({ type: 'stream', session_id, data }))
	};
}

const shot = async (page: Page, name: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png` });
};

for (const { width, touch } of [
	{ width: 390, touch: true },
	{ width: 1280, touch: false }
]) {
	test.describe(`${width}px`, () => {
		test.use({ viewport: { width, height: 844 }, hasTouch: touch, isMobile: touch });

		test('text is typed, pasted and sent while a call runs, and the call goes on', async ({ page }) => {
			test.setTimeout(60_000);
			const errors = watch(page);
			const c = await call(page);
			const text = c.composer.locator('textarea');

			const field = (await c.field.boundingBox())!;
			expect(field.height, 'the field keeps its size').toBeCloseTo(c.before.height, 0);
			expect(field.y, 'and its place').toBeCloseTo(c.before.y, 0);
			const least = touch ? 44 : 24;
			for (const button of await c.bar.getByRole('button').all()) {
				const box = (await button.boundingBox())!;
				expect(box.height).toBeGreaterThanOrEqual(least);
				expect(box.width).toBeGreaterThanOrEqual(least);
				expect(box.x + box.width).toBeLessThanOrEqual(width);
			}
			expect(
				await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
			).toBeLessThanOrEqual(0);

			const wave = (await c.bar.locator('.wave i').last().boundingBox())!;
			const said = (await c.bar.locator('.status').boundingBox())!;
			expect(said.x - wave.x - wave.width, 'the wave stands beside its status').toBeLessThanOrEqual(12);
			expect(said.x - wave.x - wave.width).toBeGreaterThanOrEqual(0);

			await text.click();
			await page.keyboard.type('see ');
			await page.keyboard.insertText('https://acme.test/widgets');
			const row = (await c.bar.boundingBox())!;
			c.tell({ type: 'state', state: 'thinking' });
			await expect(c.bar).toContainText('Thinking');
			c.tell({ type: 'state', state: 'listening' });
			await expect(c.bar).toContainText('Listening');
			expect((await c.bar.boundingBox())!.height, 'as high with other buttons').toBe(row.height);
			await expect(text).toBeFocused();
			await expect(text).toHaveValue('see https://acme.test/widgets');
			await shot(page, `typing-${width}`);

			const mute = c.bar.getByRole('button', { name: 'Mute microphone' });
			await mute.click();
			await expect(text, 'the caret stays in the message').toBeFocused();
			await c.bar.getByRole('button', { name: 'Unmute microphone' }).click();
			await expect(mute).toBeVisible();

			if (touch) await c.composer.getByRole('button', { name: 'Send', exact: true }).click();
			else await page.keyboard.press('Enter');
			await expect.poll(() => c.typed.map((m) => m.content)).toEqual(['see https://acme.test/widgets']);
			await expect(text).toHaveValue('');
			await expect(c.bar).toContainText('Listening');
			expect(c.voice.map((m) => m.type)).not.toContain('end');
			expect(c.voice.map((m) => m.type)).not.toContain('interrupt');
			expect(errors).toEqual([]);
		});

		test('a spoken message stands in the conversation before its row is stored', async ({ page }) => {
			test.setTimeout(60_000);
			const c = await call(page);
			await page.locator('[data-journey="composer"] textarea').fill('x');
			await c.composer.getByRole('button', { name: 'Send', exact: true }).click();
			await expect.poll(() => c.typed.length).toBe(1);
			const session_id = c.typed[0].session_id;
			const turn_id = '11111111-2222-4333-8444-555555555555';
			const text =
				'<cctui-session-context voice="spoken">\nThe user spoke this message aloud.\n</cctui-session-context>\n\nwater the plants';
			const line = page.locator('.line.user', { hasText: 'water the plants' });
			c.tell({ type: 'handed', session_id, turn_id, text });
			await expect(line).toHaveCount(1);
			await expect(line).toContainText('sending');
			await expect(line.getByRole('button', { name: /edit/i })).toHaveCount(0);
			await shot(page, `spoken-${width}`);
			c.tell({ type: 'received', session_id, turn_id });
			await expect(line).not.toContainText('sending');
			c.stream(session_id, { type: 'text', content: `▷ User: ${text}`, meta: false, ts: Date.now(), seq: 900_000, turn_id });
			await page.waitForTimeout(300);
			await expect(line).toHaveCount(1);
		});
	});
}
