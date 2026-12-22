import { expect, test, type Page } from '@playwright/test';
import { stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	viewport: { width: 390, height: 844 },
	hasTouch: true,
	isMobile: true,
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] }
});

test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

type Mic = { asked: unknown; got: unknown; track: MediaStreamTrack };
type Spied = typeof globalThis & { mics: Mic[] };

async function openVoiceMode(page: Page) {
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	const voice = page.locator('[data-journey="composer"] [data-journey="voice-controls"] button');
	await voice.click();
	await expect(voice).toHaveAttribute('aria-label', 'Switch to voice mode');
	await voice.click();
	await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening', { timeout: 30_000 });
}

/** The noise suppression asked for and obtained by the only open microphone. */
const openMic = (page: Page) =>
	page.evaluate(() => {
		const open = (globalThis as Spied).mics.filter((m) => m.track.readyState === 'live');
		return open.map(({ asked, got }) => ({ asked, got }));
	});

test('whisper mode is switched and remembered from voice mode on a phone', async ({ page }) => {
	const errors = watch(page);
	await page.addInitScript(() => {
		const g = globalThis as Spied;
		g.mics = [];
		const media = navigator.mediaDevices;
		const open = media.getUserMedia.bind(media);
		media.getUserMedia = async (c) => {
			const stream = await open(c);
			const track = stream.getAudioTracks()[0];
			const asked = (c?.audio as MediaTrackConstraints).noiseSuppression;
			g.mics.push({ asked, got: track.getSettings().noiseSuppression, track });
			return stream;
		};
	});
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
	let saved = {};
	await page.route('**/api/v1/settings', (route) => {
		if (route.request().method() === 'PUT') saved = route.request().postDataJSON().data;
		return route.fulfill({ json: { data: saved } });
	});
	let sockets = 0;
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		sockets++;
		ws.onMessage(() => {});
	});

	await openVoiceMode(page);
	const whisper = page.getByRole('switch', { name: 'Whisper mode' });
	await expect(whisper).not.toBeChecked();
	await expect.poll(() => openMic(page)).toEqual([{ asked: true, got: true }]);
	const row = (await page.locator('[data-journey="voice-whisper"]').boundingBox())!;
	expect(row.height).toBeGreaterThanOrEqual(44);
	expect(row.x + row.width).toBeLessThanOrEqual(390);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/whisper-off.png` });

	await page.getByText('Whisper mode', { exact: true }).tap();
	await expect(whisper).toBeChecked();
	await expect.poll(() => openMic(page)).toEqual([{ asked: false, got: false }]);
	await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening');
	expect(sockets).toBe(1);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/whisper-on.png` });

	await expect.poll(() => saved).toMatchObject({ voice: { whisper: true } });
	await page.evaluate(() => localStorage.clear());
	await page.reload();
	await openVoiceMode(page);
	await expect(whisper).toBeChecked();
	await expect.poll(() => openMic(page)).toEqual([{ asked: false, got: false }]);
	await whisper.tap();
	await expect(whisper).not.toBeChecked();
	await expect.poll(() => openMic(page)).toEqual([{ asked: true, got: true }]);

	await expect(page.locator('.toaster-host .toast')).toHaveCount(0);
	expect(errors).toEqual([]);
});
