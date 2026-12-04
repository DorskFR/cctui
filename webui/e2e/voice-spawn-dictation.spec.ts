import { expect, test } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';
import { watch } from './tiles.fixture';

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] }
});

test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

test('spawn form: the dictation confirm sits flush at the end of its bar', async ({ page }) => {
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
	await page.setViewportSize({ width: 1280, height: 900 });
	await page.goto('/sessions');
	await page.getByRole('button', { name: 'New session' }).first().click();

	const tools = page.locator('[data-journey="spawn-dictation"]');
	await tools.getByRole('button', { name: /^Dictate into the message box/ }).click();
	const confirm = tools.getByRole('button', { name: 'Stop and send' });
	await expect(confirm).toBeVisible();

	const bar = (await tools.boundingBox())!;
	const box = (await confirm.boundingBox())!;
	expect(box.x + box.width).toBe(bar.x + bar.width);
	expect(box.y).toBe(bar.y);
	expect(box.height).toBe(bar.height);
	expect(errors).toEqual([]);
});
