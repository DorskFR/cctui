import { fileURLToPath } from 'node:url';
import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { nameForVoice, stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

// The microphone hears somebody say "Mute." every three seconds; the test plays
// the server and says what it was.
const MIC = fileURLToPath(new URL('./fixtures/voice/mute.wav', import.meta.url));
test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', `--use-file-for-fake-audio-capture=${MIC}`, '--js-flags=--liftoff-only'] }
});
test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

async function call(page: Page) {
	await stubDrawer(page, { turns: 3 });
	await page.route('**/api/v1/voice/config', (route) =>
		route.fulfill({
			json: { enabled: true, stt: true, tts: true, stt_model: 'parakeet', stt_language: null, tts_model: 'kokoro', tts_voice: 'af_heart', tts_format: 'opus' }
		})
	);
	await page.route('**/api/v1/settings', (r) => r.fulfill({ json: { data: { voice: { mode: 'voice' } } } }));
	const sent: string[] = [];
	let speech: WebSocketRoute | undefined;
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		speech = ws;
		ws.onMessage((m) => {
			const type = typeof m === 'string' ? JSON.parse(m).type : 'audio';
			if (type === 'mode' && JSON.parse(String(m)).commands) ws.send(JSON.stringify({ type: 'commands' }));
			if (type === 'ping') ws.send(JSON.stringify({ type: 'pong' }));
			else sent.push(type);
		});
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	const composer = page.locator('[data-journey="composer"]');
	await composer.locator('[data-journey="voice-controls"] > button').first().click();
	await nameForVoice(page, 'Work');
	const bar = composer.locator('[data-journey="voice-live"]');
	await expect(bar).toContainText('Listening', { timeout: 30_000 });
	return { composer, bar, sent, says: (command: string) => speech?.send(JSON.stringify({ type: 'command', command })) };
}

for (const { width, touch } of [
	{ width: 390, touch: true },
	{ width: 1280, touch: false }
]) {
	test.describe(`${width}px`, () => {
		test.use({ viewport: { width, height: 844 }, hasTouch: touch, isMobile: touch });

		test('muted by voice and muted by a tap look different, and each ends its own way', async ({ page }) => {
			test.setTimeout(60_000);
			const errors = watch(page);
			const c = await call(page);
			const shot = async (name: string) => {
				if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}-${width}.png` });
			};
			await expect.poll(() => c.sent, { timeout: 15_000 }).toContain('peek');
			await expect(async () => {
				c.says('mute');
				await expect(c.bar).toContainText('Muted, say unmute', { timeout: 500 });
			}).toPass({ timeout: 10_000 });
			const unmute = c.composer.getByRole('button', { name: 'Unmute microphone' });
			await expect(unmute).toBeVisible();
			expect(await c.bar.evaluate((el) => el.scrollWidth <= el.clientWidth), 'the words fit').toBe(true);
			await shot('by-voice');

			const bubble = page.locator('[data-journey="voice-bubbles"] .current').getByRole('button');
			await expect(bubble).toHaveAccessibleName(/Muted, say unmute/);
			await bubble.click();
			await expect(page.locator('[data-journey="voice-bubbles"] .speech.menu')).toContainText('Muted, say unmute');
			await page.waitForTimeout(500);
			await shot('by-voice-panel');
			await page.keyboard.press('Escape');

			c.sent.length = 0;
			await expect.poll(() => c.sent.length, { timeout: 15_000 }).toBeGreaterThan(3);
			expect(new Set(c.sent), 'nothing leaves but short pieces to ask about').toEqual(new Set(['peek', 'audio']));

			c.says('unmute');
			await expect(c.bar).toContainText('Listening');
			await c.composer.getByRole('button', { name: 'Mute microphone' }).click();
			await expect(c.bar).toHaveText(/^\s*Muted\s*$/);
			await shot('by-tap');
			c.sent.length = 0;
			c.says('unmute');
			await page.waitForTimeout(4000);
			await expect(c.bar, 'only a tap ends it').toHaveText(/^\s*Muted\s*$/);
			expect(c.sent, 'the microphone is off').toEqual([]);
			await unmute.click();
			await expect(c.bar).toContainText('Listening');
			expect(errors).toEqual([]);
		});
	});
}

test('who talks in a call is there without touching anything, in a muted one not', async ({ page }) => {
	test.setTimeout(60_000);
	await page.clock.install();
	const said: boolean[] = [];
	await page.routeWebSocket(/\/api\/v1\/ws(\?|$)/, (ws) => {
		ws.onMessage((m) => {
			const frame = JSON.parse(String(m));
			if (frame.type === 'present') said.push(frame.present);
		});
	});
	const c = await call(page);
	const pass = () => page.clock.fastForward(5 * 60_000 + 10_000);

	await pass();
	await expect(c.bar).toContainText('Listening');
	expect(said).toEqual([]);
	await c.composer.getByRole('button', { name: 'Mute microphone' }).click();
	await pass();
	await expect.poll(() => said).toEqual([false]);
	await c.composer.getByRole('button', { name: 'Unmute microphone' }).click();
	await expect.poll(() => said).toEqual([false, true]);
});
