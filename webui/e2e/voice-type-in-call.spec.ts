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

		test('the call stands at the end of the line, the message stays free, and nothing moves', async ({ page }) => {
			test.setTimeout(60_000);
			const errors = watch(page);
			const c = await call(page);
			const text = c.composer.locator('textarea');
			const send = c.composer.getByRole('button', { name: /^Send( now)?$/ });
			const mute = c.composer.getByRole('button', { name: /^(Mute|Unmute) microphone$/ });
			const high = (await c.composer.boundingBox())!;
			const at = async () => ({ bar: await c.bar.boundingBox(), send: await send.boundingBox(), mute: await mute.boundingBox() });
			const first = await at();
			const steady = async (when: string) => {
				expect(await c.field.boundingBox(), when).toEqual(c.before);
				expect(await c.composer.boundingBox(), when).toEqual(high);
				expect(await at(), when).toEqual(first);
			};
			const box = async (l: ReturnType<Page['locator']>) => (await l.boundingBox())!;

			await steady('listening');
			await expect(send).toBeDisabled();
			await expect(text).toBeVisible();
			expect(first.bar!.x, 'the call is at the end').toBeGreaterThan(c.before.x + c.before.width / 4);
			expect(first.send!.x).toBeGreaterThanOrEqual(first.bar!.x + first.bar!.width - 1);
			expect(first.mute!.x).toBeGreaterThanOrEqual(first.send!.x + first.send!.width - 1);
			expect(first.mute!.x + first.mute!.width).toBeGreaterThan(c.before.x + c.before.width - 4);
			const lead = await box(c.composer.locator('.ig-leading'));
			expect(first.bar!.x - lead.x - lead.width, 'room to type').toBeGreaterThan(width === 390 ? 45 : 300);
			expect(
				await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)
			).toBeLessThanOrEqual(0);
			await shot(page, `listening-${width}`);

			for (const [state, word] of [['thinking', 'Thinking'], ['listening', 'Listening']]) {
				c.tell({ type: 'state', state });
				await expect(c.bar).toContainText(word);
				await steady(word);
				await shot(page, `${state}-${width}`);
			}
			await mute.click();
			await expect(c.bar).toContainText('Muted');
			await steady('muted');
			await shot(page, `muted-${width}`);
			await mute.click();

			// On the word of the call: what lies there is the field.
			const said = await box(c.bar.locator('.status'));
			await page.mouse.click(said.x + said.width / 2, said.y + said.height / 2);
			await expect(text).toBeFocused();
			await page.keyboard.type('see it');
			await expect(send).toBeEnabled();
			if (!touch) await steady('a short text');
			await shot(page, `text-${width}`);
			c.tell({ type: 'state', state: 'speaking' });
			await expect(c.bar).toContainText('Speaking');
			if (!touch) await steady('speaking over a text');
			await expect(c.composer.getByRole('button', { name: 'Send', exact: true })).toBeEnabled();
			c.tell({ type: 'state', state: 'listening' });

			await page.keyboard.insertText(`${' and then write down what each of the widgets does'.repeat(4)}`);
			const words = await box(text);
			expect(words.height).toBeGreaterThan(c.before.height);
			const bar = await box(c.bar);
			expect(bar.y, 'a long text gets the whole width, the call stands below it').toBeGreaterThan(words.y + words.height / 3);
			await shot(page, `long-${width}`);
			await text.fill('https://acme.test/widgets');

			if (touch) await send.click();
			else await text.press('Enter');
			await expect.poll(() => c.typed.map((m) => m.content)).toEqual(['https://acme.test/widgets']);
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
