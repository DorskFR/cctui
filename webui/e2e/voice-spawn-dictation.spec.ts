import { expect, test } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';
import { resize, watch } from './tiles.fixture';

const VOICE_CONFIG = {
	enabled: true,
	stt: true,
	tts: true,
	stt_model: 'parakeet',
	stt_language: null,
	tts_model: 'kokoro',
	tts_voice: 'af_heart',
	tts_format: 'opus'
};

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] }
});

test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

test('spawn form: the dictation confirm sits flush at the end of its bar', async ({ page }) => {
	const errors = watch(page);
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

const WIDTHS = [360, 390];

test('phone spawn form: the strip takes its own row above the prompt and X leaves Transcribing…', async ({ page }, testInfo) => {
	const errors = watch(page);
	await stubDrawer(page, { turns: 3 });
	await page.route('**/api/v1/voice/config', (route) => route.fulfill({ json: VOICE_CONFIG }));
	let transcribing = false;
	await page.route('**/api/v1/voice/transcribe', () => {
		transcribing = true;
	});
	await page.setViewportSize({ width: WIDTHS[0], height: 844 });
	await page.goto('/sessions');
	await page.getByRole('button', { name: 'New session' }).first().click();

	const label = page.locator('label[for="sp-prompt"]');
	const lines = () =>
		label.evaluate((el) => {
			const range = document.createRange();
			range.selectNodeContents(el);
			return new Set([...range.getClientRects()].map((r) => Math.round(r.top))).size;
		});
	const tools = page.locator('[data-journey="spawn-dictation"]');
	await tools.getByRole('button', { name: /^Dictate into the message box/ }).click();
	const strip = tools.locator('[data-journey="voice-recording"]');
	await expect(strip).toHaveAttribute('data-phase', 'recording');
	await expect(tools.getByRole('button', { name: /^Dictate into the message box/ })).toHaveCount(0);

	const prompt = page.locator('#sp-prompt');
	const geometry = async () => {
		const t = (await tools.boundingBox())!;
		const p = (await prompt.boundingBox())!;
		const l = (await label.boundingBox())!;
		return { t, p, l };
	};
	const assertLayout = async () => {
		const { t, p, l } = await geometry();
		expect(await lines()).toBe(1);
		expect(t.y).toBeGreaterThanOrEqual(l.y + l.height);
		expect(t.y + t.height + 1).toBeLessThanOrEqual(p.y);
		expect(Math.abs(t.width - p.width)).toBeLessThanOrEqual(2);
		const boxMd = await page.evaluate(() => {
			const probe = document.body.appendChild(document.createElement('div'));
			probe.style.height = 'var(--box-md)';
			const h = probe.getBoundingClientRect().height;
			probe.remove();
			return h;
		});
		expect(boxMd).toBeGreaterThan(0);
		for (const b of await strip.getByRole('button').all()) {
			expect((await b.boundingBox())!.height).toBeGreaterThanOrEqual(boxMd - 0.5);
		}
	};
	const everyWidth = async (phase: string) => {
		for (const width of WIDTHS)
			await test.step(`${phase} at ${width}px`, async () => {
				await resize(page, { width, height: 844 });
				await assertLayout();
				await strip.getByRole('button', { name: 'Discard recording' }).click({ trial: true });
				if (phase === 'recording') await strip.getByRole('button', { name: 'Stop and send' }).click({ trial: true });
				await page.screenshot({ path: testInfo.outputPath(`spawn-dictation-${width}-${phase}.png`) });
			});
	};
	await everyWidth('recording');

	// Under SILENT_CLIP_MS (1.5 s) a clip whose fake-device tone isn't heard as a voice is dropped.
	await expect(strip).toContainText('0:02', { timeout: 5_000 });
	await strip.getByRole('button', { name: 'Stop and send' }).click();
	await expect(strip).toHaveAttribute('data-phase', 'transcribing');
	await expect.poll(() => transcribing).toBe(true);
	await expect(strip).toContainText('Transcribing…');
	await expect(strip.getByRole('button', { name: 'Stop and send' })).toBeDisabled();
	await expect(strip.getByRole('button', { name: 'Stop and send' })).not.toHaveClass(/btn-primary/);
	await everyWidth('transcribing');

	await strip.getByRole('button', { name: 'Discard recording' }).click();
	await expect(strip).toHaveCount(0);
	await expect(tools.getByRole('button', { name: /^Dictate into the message box/ })).toBeVisible();
	await expect(prompt).toHaveValue('');
	for (const width of WIDTHS) {
		await resize(page, { width, height: 844 });
		expect(await lines()).toBe(1);
	}
	expect(errors).toEqual([]);
});
