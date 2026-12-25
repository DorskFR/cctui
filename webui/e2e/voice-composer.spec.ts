import { expect, test, type Page } from '@playwright/test';
import { stubDrawer, nameForVoice, waitForDrawerOpen } from './drawer.fixture';
import { watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--js-flags=--liftoff-only'] }
});

test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

async function open(page: Page, width: number) {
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
	await page.route('**/api/v1/voice/transcribe', (route) => route.fulfill({ json: { text: 'dictated words' } }));
	await page.routeWebSocket(/\/ws\/voice/, (ws) => ws.onMessage(() => {}));
	await page.setViewportSize({ width, height: 844 });
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
}

async function shot(page: Page, name: string) {
	if (!SHOTS) return;
	const composer = page.locator('[data-journey="composer"]');
	const box = await composer.boundingBox();
	const vp = page.viewportSize()!;
	const top = Math.max(0, (box?.y ?? vp.height) - 120);
	await page.screenshot({
		path: `${SHOTS}/${name}.png`,
		clip: { x: 0, y: top, width: vp.width, height: vp.height - top }
	});
}

const glyph = async (page: Page, name: string | RegExp) => {
	const button = page.getByRole('button', { name });
	const b = (await button.boundingBox())!;
	const g = (await button.locator('svg').first().boundingBox())!;
	return { box: [Math.round(b.width), Math.round(b.height)], glyph: [Math.round(g.width), Math.round(g.height)] };
};

const box = async (target: ReturnType<Page['locator']>) => {
	const b = (await target.boundingBox())!;
	return { x: b.x, y: b.y, right: b.x + b.width, bottom: b.y + b.height };
};

for (const width of [390, 1280]) {
	test.describe(`${width}px`, () => {
		test('dictation and voice mode share the one line of the field: the end slot is Send, then Mute', async ({ page }) => {
			test.setTimeout(60_000);
			const errors = watch(page);
			const ortModule = page.waitForResponse((r) => r.url().endsWith('/vad/ort-wasm-simd-threaded.mjs'), { timeout: 0 });
			await open(page, width);
			const composer = page.locator('[data-journey="composer"]');
			const field = composer.locator('.field');
			const text = composer.locator('textarea');
			const slot = composer.locator('.ig-trailing');
			const end = slot.locator('button');
			const send = composer.getByRole('button', { name: 'Send', exact: true });
			const voice = composer.locator('[data-journey="voice-controls"] > button').first();
			const pick = async (mode: string) => {
				await composer.getByRole('button', { name: 'Voice modes' }).click();
				await page.getByRole('radio', { name: mode }).click();
			};

			await expect(composer.getByRole('button', { name: 'Live voice' })).toHaveCount(0);
			await expect(voice).toHaveCount(1);
			await expect(send).toBeDisabled();

			const mic = await glyph(page, /^Dictate into the message box/);
			expect(mic.glyph).toEqual([20, 20]);
			expect(mic.box).toEqual([40, 38]);
			if (await composer.locator('[data-journey="attach"]').count()) {
				expect(await glyph(page, 'Attach files')).toEqual(mic);
			}
			const radius = (el: HTMLElement) => getComputedStyle(el).borderTopRightRadius;
			expect(await send.evaluate(radius)).not.toBe('9999px');
			const idle = await box(slot);
			const idleRadius = await end.last().evaluate(radius);
			expect(idleRadius).not.toBe('0px');
			const frame = await box(field);
			expect(frame.right - idle.right).toBeCloseTo(1, 0);
			expect(idle.y - frame.y).toBeCloseTo(1, 0);
			expect(frame.bottom - idle.bottom).toBeCloseTo(1, 0);
			await shot(page, `${width}-idle`);

			await text.fill('hello');
			await expect(send).toBeEnabled();
			await text.fill('');
			await expect(send).toBeDisabled();

			const spot = await voice.boundingBox();
			await voice.click();
			const recording = composer.locator('[data-journey="voice-recording"]');
			await expect(recording).toBeVisible();
			await expect(voice).toHaveAttribute('aria-pressed', 'true');
			expect(await voice.boundingBox()).toEqual(spot);
			await expect(recording.getByRole('button')).toHaveCount(1);
			await expect(end).toHaveText('Send');
			await expect(end).toBeEnabled();
			const live = await box(end);
			expect([live.y, live.right, live.bottom]).toEqual([idle.y, idle.right, idle.bottom]);
			expect(await end.evaluate(radius)).toBe(idleRadius);
			const wave = await box(recording);
			expect(wave.right).toBeLessThanOrEqual(live.x);
			await expect(recording).toContainText('0:02', { timeout: 5_000 });
			await shot(page, `${width}-recording`);
			await end.click();
			await expect(recording).toHaveCount(0);
			await expect(page.getByText('dictated words').first()).toBeVisible({ timeout: 10_000 });
			await expect(text).toHaveValue('');
			await expect(send).toBeDisabled();

			await pick('Voice');
			await nameForVoice(page, 'Work');
			const bar = composer.locator('[data-journey="voice-live"]');
			await expect(bar).toBeVisible();
			await expect(composer).toBeVisible();
			const mjs = await ortModule;
			expect(mjs.status()).toBe(200);
			expect(mjs.headers()['content-type']).toMatch(/^(text|application)\/javascript/);
			await expect(bar, 'the speech detector started').toContainText('Listening', { timeout: 30_000 });
			expect(await voice.boundingBox()).toEqual(spot);
			await expect(voice).toHaveAttribute('aria-label', 'Leave voice mode');
			await expect(bar.locator('.wave')).toBeVisible();
			const liveWave = await bar.locator('.wave').boundingBox();
			expect(liveWave?.width ?? 0).toBeGreaterThan(width < 600 ? 12 : 48);
			const newest = (await bar.locator('.wave i').last().boundingBox())!;
			expect(newest.width).toBeGreaterThanOrEqual(2);
			expect(newest.x + newest.width).toBeLessThanOrEqual(liveWave!.x + liveWave!.width + 0.5);
			const last = end.last();
			await expect(last.locator('.mute > span')).toHaveText('Mute');
			const mute = await box(last);
			expect([mute.y, mute.right, mute.bottom]).toEqual([idle.y, idle.right, idle.bottom]);
			expect(await last.evaluate(radius)).toBe(idleRadius);
			expect((await box(bar)).right).toBeLessThanOrEqual(mute.x);
			expect(await box(field)).toEqual(frame);
			await expect(text, 'free to type in').toBeVisible();
			await shot(page, `${width}-live`);
			await last.click();
			await expect(last.locator('.mute > span')).toHaveText('Unmute');
			await expect(last).toHaveAttribute('aria-label', 'Unmute microphone');
			await shot(page, `${width}-live-muted`);

			await pick('Mic');
			await expect(bar).toHaveCount(0);
			await expect(recording).toBeVisible();
			await expect(end).toHaveText('Send');
			await pick('Voice');
			await expect(bar).toBeVisible();
			await voice.click();
			await expect(bar).toHaveCount(0);
			await expect(send).toBeVisible();
			expect(await box(slot)).toEqual(idle);

			await expect(page.locator('.toaster-host .toast')).toHaveCount(0);
			expect(errors).toEqual([]);
		});
	});
}
