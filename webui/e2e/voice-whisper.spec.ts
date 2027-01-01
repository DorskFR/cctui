import { expect, test, type Page } from '@playwright/test';
import { stubDrawer, nameForVoice, waitForDrawerOpen } from './drawer.fixture';
import { watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--js-flags=--liftoff-only'] }
});

test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

type Mic = { asked: unknown; got: unknown; track: MediaStreamTrack };
type Spied = typeof globalThis & { mics: Mic[] };

/** The noise suppression obtained by each open microphone. */
const openMics = (page: Page) =>
	page.evaluate(() =>
		(globalThis as Spied).mics.filter((m) => m.track.readyState === 'live').map(({ asked, got }) => ({ asked, got }))
	);
const NORMAL = [{ asked: true, got: true }];
const WHISPER = [{ asked: false, got: false }];

async function setup(page: Page) {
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
	let saved = {};
	await page.route('**/api/v1/settings', (route) => {
		if (route.request().method() === 'PUT') saved = route.request().postDataJSON().data;
		return route.fulfill({ json: { data: saved } });
	});
	await page.route('**/api/v1/voice/transcribe', (route) => route.fulfill({ json: { text: 'dictated words' } }));
	const server = { sockets: 0, open: 0, audio: 0 };
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		server.sockets++;
		server.open++;
		ws.onMessage((m) => {
			if (typeof m !== 'string') server.audio++;
		});
		ws.onClose(() => server.open--);
	});
	return { server, saved: () => saved };
}

async function openSession(page: Page) {
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
}

const CASES = [
	{ name: 'phone', use: { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true } },
	{ name: 'desktop', use: { viewport: { width: 1280, height: 844 } } }
];

for (const { name, use } of CASES) {
	test.describe(name, () => {
		test.use(use);

		test('one button holds the three voice modes', async ({ page }) => {
			const errors = watch(page);
			const { server, saved } = await setup(page);
			await openSession(page);
			const composer = page.locator('[data-journey="composer"]');
			const button = composer.locator('[data-journey="voice-controls"] > button').first();
			const arrow = composer.getByRole('button', { name: 'Voice modes' });
			const row = (label: string) => page.getByRole('radio', { name: label });
			const bar = page.locator('[data-journey="voice-live"]');
			const shot = async (id: string) => {
				if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}-${id}.png` });
			};
			const tap = async (target: typeof button) => (name === 'phone' ? target.tap() : target.click());

			await expect(button).toHaveAttribute('data-mode', 'mic');
			await shot('idle');
			await tap(arrow);
			await expect(row('Mic')).toBeVisible();
			await expect(page.locator('[data-journey="voice-menu"]').getByRole('radio')).toHaveCount(3);
			const min = name === 'phone' ? 44 : 24;
			for (const target of [row('Mic'), row('Voice'), row('Whisper')]) {
				const b = (await target.boundingBox())!;
				expect(Math.min(b.width, b.height)).toBeGreaterThanOrEqual(min);
			}
			// These two stand inside the field's border.
			for (const target of [button, arrow]) {
				const b = (await target.boundingBox())!;
				expect(Math.min(b.width, b.height)).toBeGreaterThanOrEqual(min - 2);
			}
			const menu = (await row('Whisper').boundingBox())!;
			expect(menu.y + menu.height).toBeLessThanOrEqual((await button.boundingBox())!.y);
			await shot('menu');

			await tap(row('Whisper'));
			await nameForVoice(page, 'Work');
			await expect(bar).toContainText('Listening', { timeout: 30_000 });
			await expect(button).toHaveAttribute('data-mode', 'whisper');
			await expect.poll(() => openMics(page)).toEqual(WHISPER);
			const strip = (await bar.boundingBox())!;
			const inside = await bar.evaluate((el) => el.scrollWidth <= el.clientWidth);
			expect(inside).toBe(true);
			const by = (await arrow.boundingBox())!;
			expect(strip.x, 'in the line of the field').toBeGreaterThanOrEqual(by.x + by.width);
			expect(Math.abs(strip.y + strip.height / 2 - by.y - by.height / 2)).toBeLessThanOrEqual(1);
			expect((await bar.locator('.wave').boundingBox())!.width).toBeGreaterThan(name === 'phone' ? 16 : 24);
			await shot('whisper');

			await tap(arrow);
			await tap(row('Voice'));
			await expect(button).toHaveAttribute('data-mode', 'voice');
			await expect.poll(() => openMics(page)).toEqual(NORMAL);
			expect(server.sockets).toBe(1);
			await shot('voice');

			await tap(arrow);
			await tap(row('Mic'));
			await expect(bar).toHaveCount(0);
			await expect(composer.locator('[data-journey="voice-recording"]')).toBeVisible();
			await expect(composer.locator('[data-journey="voice-recording"]')).toContainText('0:02', { timeout: 10_000 });
			await shot('mic');

			await tap(arrow);
			await tap(row('Whisper'));
			await expect(composer.locator('textarea')).toHaveValue(/dictated words/);
			await expect(bar, 'the call stands beside the draft').toBeVisible();
			await expect.poll(() => openMics(page)).toEqual(WHISPER);
			await expect(button).toHaveAttribute('aria-label', 'Leave voice mode');
			await tap(button);
			await expect(bar).toHaveCount(0);
			await expect.poll(() => openMics(page)).toEqual([]);

			await expect.poll(saved).toMatchObject({ voice: { mode: 'whisper', sessions: [] } });
			await page.evaluate(() => localStorage.clear());
			await page.reload();
			await openSession(page);
			await expect(button).toHaveAttribute('data-mode', 'whisper');
			await tap(button);
			await nameForVoice(page, 'Work');
			await expect(bar).toContainText('Listening', { timeout: 30_000 });
			await expect.poll(() => openMics(page)).toEqual(WHISPER);

			await expect(page.locator('.toaster-host .toast')).toHaveCount(0);
			expect(errors).toEqual([]);
		});
	});
}

test('the modes open and pick from the keyboard', async ({ page }) => {
	await setup(page);
	await openSession(page);
	const button = page.locator('[data-journey="voice-controls"] > button').first();
	await button.focus();
	await page.keyboard.press('ArrowUp');
	await expect(page.getByRole('radio', { name: 'Mic' })).toBeFocused();
	await page.keyboard.press('ArrowDown');
	await page.keyboard.press('Enter');
	await nameForVoice(page, 'Work');
	await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening', { timeout: 30_000 });
	await expect(button).toHaveAttribute('data-mode', 'voice');
	await page.getByRole('button', { name: 'Voice modes' }).focus();
	await page.keyboard.press('Enter');
	await expect(page.getByRole('radio', { name: 'Voice' })).toBeFocused();
	await page.keyboard.press('Escape');
	await expect(page.locator('[data-journey="voice-menu"]')).toBeHidden();
	await expect(page.locator('[data-journey="voice-live"]')).toBeVisible();
});
