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

		test('the call stands in the line of the message; a tap makes it the message, and the call goes on', async ({ page }) => {
			test.setTimeout(60_000);
			const errors = watch(page);
			const c = await call(page);
			const text = c.composer.locator('textarea');
			const line = c.composer.getByRole('button', { name: 'Write a message' });
			const send = c.composer.getByRole('button', { name: 'Send', exact: true });
			const mute = c.composer.getByRole('button', { name: 'Mute microphone' });
			const high = (await c.composer.boundingBox())!;
			const steady = async (when: string) => {
				expect(await c.field.boundingBox(), when).toEqual(c.before);
				expect(await c.composer.boundingBox(), when).toEqual(high);
			};

			await steady('the line');
			await expect(text).toBeHidden();
			await expect(send).toBeHidden();
			expect((await c.bar.boundingBox())!.y).toBeGreaterThanOrEqual(c.before.y);
			const wave = (await c.bar.locator('.wave i').last().boundingBox())!;
			const said = (await c.bar.locator('.status').boundingBox())!;
			expect(said.x - wave.x - wave.width, 'the wave stands beside its status').toBeLessThanOrEqual(12);
			expect(said.x - wave.x - wave.width).toBeGreaterThanOrEqual(0);
			expect(
				await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
			).toBeLessThanOrEqual(0);
			await shot(page, `line-${width}`);

			c.tell({ type: 'state', state: 'speaking' });
			await expect(c.bar).toContainText('Speaking');
			await steady('speaking');
			await shot(page, `speaking-${width}`);
			c.tell({ type: 'state', state: 'listening' });
			await expect(c.bar).toContainText('Listening');
			await mute.click();
			await expect(c.bar).toContainText('Muted');
			await steady('muted');
			await shot(page, `muted-${width}`);
			await c.composer.getByRole('button', { name: 'Unmute microphone' }).click();

			// On the words themselves, not only beside them.
			await page.mouse.click(said.x + said.width / 2, said.y + said.height / 2);
			await expect(text).toBeFocused();
			await expect(c.bar).toHaveCount(0);
			await expect(mute).toHaveCount(0);
			await expect(send).toBeVisible();
			await steady('the field');
			await shot(page, `writing-${width}`);
			await page.keyboard.press('Escape');
			await expect(c.bar).toBeVisible();
			await expect(c.composer, 'Escape does not close the conversation').toBeVisible();

			await line.focus();
			await page.keyboard.press('Enter');
			await expect(text).toBeFocused();
			await expect(text).toHaveValue('');
			await text.blur();
			await expect(c.bar).toBeVisible();

			await line.focus();
			await page.keyboard.type('see ');
			await steady('a short draft');
			await page.keyboard.insertText('https://acme.test/widgets');
			await expect(text, 'the first letter is not lost').toHaveValue('see https://acme.test/widgets');
			await text.blur();
			await expect(text, 'a draft is never hidden').toBeVisible();
			await shot(page, `draft-${width}`);

			if (touch) await send.click();
			else await text.press('Enter');
			await expect.poll(() => c.typed.map((m) => m.content)).toEqual(['see https://acme.test/widgets']);
			await expect(c.bar).toContainText('Listening');
			await expect(text).toHaveValue('');
			await steady('after sending');
			expect(c.voice.map((m) => m.type)).not.toContain('end');
			expect(c.voice.map((m) => m.type)).not.toContain('interrupt');
			expect(errors).toEqual([]);
		});

		test('a spoken message stands in the conversation before its row is stored', async ({ page }) => {
			test.setTimeout(60_000);
			const c = await call(page);
			await c.composer.getByRole('button', { name: 'Write a message' }).click();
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
