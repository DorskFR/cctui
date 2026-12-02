import { expect, test, type Page } from '@playwright/test';
import { stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] }
});

test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

async function open(page: Page, width: number) {
	await stubDrawer(page);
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
	const composer = page.locator('[data-journey="composer"], [data-journey="voice-live"]').first();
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

for (const width of [390, 1280]) {
	test.describe(`${width}px`, () => {
		test('one voice button: tap records inline, tap again goes live, Send stays Send', async ({ page }) => {
			const errors = watch(page);
			await open(page, width);
			const composer = page.locator('[data-journey="composer"]');
			const box = composer.locator('textarea');
			const send = composer.getByRole('button', { name: 'Send', exact: true });
			const voice = composer.locator('[data-journey="voice-controls"] button');

			await expect(page.getByRole('button', { name: 'More voice options' })).toHaveCount(0);
			await expect(composer.getByRole('button', { name: 'Live voice' })).toHaveCount(0);
			await expect(voice).toHaveCount(1);
			await expect(send).toBeDisabled();

			const mic = await glyph(page, /^Dictate into the message box/);
			expect(mic.glyph).toEqual([20, 20]);
			expect(mic.box).toEqual([40, 40]);
			if (await composer.locator('[data-journey="attach"]').count()) {
				expect(await glyph(page, 'Attach files')).toEqual(mic);
			}
			const radius = (el: HTMLElement) => getComputedStyle(el).borderTopRightRadius;
			expect(await send.evaluate(radius)).not.toBe('9999px');
			await shot(page, `${width}-idle`);

			await box.fill('hello');
			await expect(send).toBeEnabled();
			await box.fill('');
			await expect(send).toBeDisabled();

			const spot = (await voice.boundingBox())!;
			await voice.click();
			const recording = composer.locator('[data-journey="voice-recording"]');
			await expect(recording).toBeVisible();
			await expect(voice).toHaveAttribute('aria-label', 'Switch to voice mode');
			await expect(voice).toBeVisible();
			expect(await voice.boundingBox()).toEqual(spot);
			await expect(recording.getByRole('button', { name: 'Discard recording' })).toBeVisible();
			await expect(recording).toContainText('0:02', { timeout: 5_000 });
			await shot(page, `${width}-recording`);
			await recording.getByRole('button', { name: 'Stop and send' }).click();
			await expect(recording).toHaveCount(0);
			await expect(box).toHaveValue(/dictated words/, { timeout: 10_000 });
			await expect(send).toBeEnabled();

			await box.fill('');
			await voice.click();
			await expect(recording).toBeVisible();
			await page.mouse.click(spot.x + spot.width / 2, spot.y + spot.height / 2);
			const bar = page.locator('[data-journey="voice-live"]');
			await expect(bar).toBeVisible();
			await expect(composer).toBeHidden();
			await expect(bar.getByRole('button', { name: 'Mute microphone' })).toBeVisible();
			await shot(page, `${width}-live`);
			await bar.getByRole('button', { name: 'End' }).click();
			await expect(bar).toHaveCount(0);
			await expect(composer).toBeVisible();
			await expect(send).toBeVisible();

			await expect(page.locator('.toaster-host .toast')).toHaveCount(0);
			expect(errors).toEqual([]);
		});
	});
}
