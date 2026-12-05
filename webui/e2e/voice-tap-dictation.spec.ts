import { expect, test } from '@playwright/test';
import { stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { watch } from './tiles.fixture';

const MOBILE = { width: 390, height: 844 };

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] }
});

test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

test('390px: dictation records inside the composer with one tap and Send sends it', async ({
	page
}) => {
	const errors = watch(page);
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
	await page.route('**/api/v1/voice/transcribe', (route) =>
		route.fulfill({ json: { text: 'hello from the microphone' } })
	);

	await page.setViewportSize(MOBILE);
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);

	const mic = page.getByRole('button', { name: /^Dictate into the message box/ });
	await mic.click();

	const recording = page.locator('[data-journey="composer"] [data-journey="voice-recording"]');
	await expect(recording).toBeVisible();
	const stop = page.locator('[data-journey="composer"] .ig-trailing button');
	await expect(stop).toHaveText('Send');
	const field = await page.locator('[data-journey="composer"] .field').boundingBox();
	const bar = await recording.boundingBox();
	expect(field && bar).toBeTruthy();
	expect(bar!.y).toBeGreaterThanOrEqual(field!.y - 1);
	expect(bar!.y + bar!.height).toBeLessThanOrEqual(field!.y + field!.height + 1);
	const box = await stop.boundingBox();
	expect(box!.height).toBe(field!.height - 2);
	expect(box!.x + box!.width).toBe(field!.x + field!.width - 1);

	// Under SILENT_CLIP_MS (1.5 s) a clip whose fake-device tone isn't heard as a voice is dropped.
	await expect(recording).toContainText('0:02', { timeout: 5_000 });
	await stop.click();

	await expect(recording).toHaveCount(0);
	await expect(page.getByText('hello from the microphone').first()).toBeVisible({ timeout: 10_000 });
	await expect(page.locator('[data-journey="composer"] textarea')).toHaveValue('');
	await expect(page.locator('.toaster-host .toast')).toHaveCount(0);
	expect(errors).toEqual([]);
});
