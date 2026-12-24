import { expect, test, type Page } from '@playwright/test';
import { nameForVoice, SESSIONS, stubDrawer } from './drawer.fixture';
import { watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream'] }
});
test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

type Override = { voice: string | null; speed: number | null };
type Mic = { echo: unknown; track: MediaStreamTrack };
type Spied = typeof globalThis & { mics: Mic[] };

const S = SESSIONS[1];
const VOICES = ['harper', 'juno', 'ryan'];

/** The echo cancelling asked for by each open microphone. */
const openMics = (page: Page) =>
	page.evaluate(() =>
		(globalThis as Spied).mics.filter((m) => m.track.readyState === 'live').map((m) => m.echo)
	);

async function setup(page: Page) {
	await page.addInitScript(() => {
		const g = globalThis as Spied;
		g.mics = [];
		const media = navigator.mediaDevices;
		const open = media.getUserMedia.bind(media);
		media.getUserMedia = async (c) => {
			const stream = await open(c);
			const echo = (c?.audio as MediaTrackConstraints).echoCancellation;
			g.mics.push({ echo, track: stream.getAudioTracks()[0] });
			return stream;
		};
	});
	await stubDrawer(page);
	const sessions = SESSIONS.map((s) => ({ ...s }) as typeof S & { voice_override?: Override });
	const puts: Override[] = [];
	await page.route(/\/api\/v1\/sessions(\?.*)?$/, (route) =>
		route.fulfill({ json: { sessions, total: sessions.length } })
	);
	await page.route(`**/api/v1/sessions/${S.id}`, (route) => route.fulfill({ json: sessions[1] }));
	await page.route(`**/api/v1/sessions/${S.id}/voice`, (route) => {
		const over = route.request().postDataJSON() as Override;
		puts.push(over);
		sessions[1].voice_override = over.voice || over.speed ? over : undefined;
		return route.fulfill({ json: sessions[1] });
	});
	await page.route('**/api/v1/voice/config', (route) =>
		route.fulfill({
			json: {
				enabled: true,
				stt: true,
				tts: true,
				stt_model: 'parakeet',
				stt_language: null,
				tts_model: 'phonon-en',
				tts_voice: 'harper',
				tts_format: 'opus'
			}
		})
	);
	await page.route('**/api/v1/voice/voices', (route) => route.fulfill({ json: { voices: VOICES } }));
	let saved: Record<string, unknown> = { voice: { speeds: { juno: 0.75 } } };
	await page.route('**/api/v1/settings', (route) => {
		if (route.request().method() === 'PUT') saved = route.request().postDataJSON().data;
		return route.fulfill({ json: { data: saved } });
	});
	const server = { sockets: 0, modes: [] as { voice?: string | null }[] };
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		server.sockets++;
		ws.onMessage((m) => {
			if (typeof m === 'string' && m.includes('"type":"mode"')) server.modes.push(JSON.parse(m));
		});
	});
	return { puts, server, saved: () => saved };
}

const menu = (page: Page) => page.locator('[data-journey="voice-menu"]');
const openMenu = (page: Page) => page.getByRole('button', { name: 'Voice modes' }).click();
async function openSession(page: Page) {
	await page.goto(`/sessions/${S.id}`);
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	// The drawer slides in, and the menu is placed beside its button.
	await page.waitForTimeout(600);
}

for (const { name, use } of [
	{ name: 'phone', use: { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true } },
	{ name: 'small phone', use: { viewport: { width: 360, height: 640 }, hasTouch: true, isMobile: true } },
	{ name: 'desktop', use: { viewport: { width: 1280, height: 844 } } }
]) {
	test.describe(name, () => {
		test.use(use);

		test('voice, speed and echo are changed during live voice, which goes on', async ({ page }) => {
			test.setTimeout(60_000);
			const errors = watch(page);
			const { puts, server, saved } = await setup(page);
			await openSession(page);
			await openMenu(page);
			await menu(page).getByRole('radio', { name: 'Voice' }).click();
			await nameForVoice(page, 'Work');
			await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening', { timeout: 30_000 });
			await expect(menu(page)).toBeHidden();
			await expect.poll(() => openMics(page)).toEqual([true]);
			expect(server.modes).toMatchObject([{ voice: null }]);

			await openMenu(page);
			const voice = menu(page).getByLabel('Voice', { exact: true });
			const speed = menu(page).getByLabel('Speed');
			await expect(voice.locator('option')).toHaveText(['Default (harper)', ...VOICES]);
			await expect(speed.locator('option').first()).toHaveText('Default (1×)');
			const panel = page.locator('[data-journey="voice-controls"] [popover]');
			// It grows as it opens.
			await panel.evaluate((el) => Promise.all(el.getAnimations({ subtree: true }).map((a) => a.finished.catch(() => undefined))));
			const box = (await panel.boundingBox())!;
			expect(box.x).toBeGreaterThanOrEqual(0);
			expect(box.x + box.width).toBeLessThanOrEqual(use.viewport.width);
			expect(box.y).toBeGreaterThanOrEqual(0);
			expect(box.y + box.height).toBeLessThanOrEqual(use.viewport.height);
			if (use.viewport.width !== 1280)
				for (const control of await menu(page).locator('select, [role="radio"], a').all())
					expect((await control.boundingBox())!.height).toBeGreaterThanOrEqual(43.5);
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/voice-menu-${use.viewport.width}.png` });

			await voice.selectOption('juno');
			await expect.poll(() => puts).toEqual([{ voice: 'juno', speed: null }]);
			expect(server.modes.at(-1)).toEqual({ type: 'mode', voice: 'juno' });
			await expect(speed.locator('option').first(), 'the voice has its own speed').toHaveText('Default (0.75×)');
			await speed.selectOption('1.5');
			await expect.poll(() => puts.at(-1)).toEqual({ voice: 'juno', speed: 1.5 });
			await voice.selectOption('ryan');
			await expect.poll(() => puts.at(-1), 'another voice starts at its own speed').toEqual({ voice: 'ryan', speed: null });

			await menu(page).getByLabel('Echo cancelling').selectOption('off');
			await expect.poll(() => openMics(page), 'the microphone is opened anew').toEqual([false]);
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/voice-menu-picked-${use.viewport.width}.png` });

			await voice.selectOption('');
			await expect.poll(() => puts.at(-1)).toEqual({ voice: null, speed: null });
			expect(server.modes.at(-1), 'back on the instance voice').toEqual({ type: 'mode', voice: '' });
			await expect(menu(page), 'only a mode closes it').toBeVisible();
			await page.keyboard.press('Escape');
			await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening');
			expect(server.sockets).toBe(1);
			expect(JSON.stringify(saved())).not.toContain('echo');
			expect(errors).toEqual([]);
		});
	});
}

test('a pick of the session is shown after a reload, and by the keyboard', async ({ page }) => {
	const { puts } = await setup(page);
	await openSession(page);
	const arrow = page.getByRole('button', { name: 'Voice modes' });
	await arrow.focus();
	await page.keyboard.press('Enter');
	await expect(menu(page).getByRole('radio', { name: 'Mic' })).toBeFocused();
	await page.keyboard.press('Tab');
	await expect(menu(page).getByLabel('Voice', { exact: true })).toBeFocused();
	await expect(menu(page).getByLabel('Voice', { exact: true }).locator('option')).toHaveCount(4);
	await page.keyboard.press('j');
	await expect.poll(() => puts).toEqual([{ voice: 'juno', speed: null }]);
	await page.keyboard.press('Escape');
	await expect(menu(page)).toBeHidden();
	await expect(page.locator('[data-journey="composer"]'), 'only the menu closed').toBeVisible();
	await page.reload();
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	await page.waitForTimeout(600);
	await openMenu(page);
	await expect(menu(page).getByLabel('Voice', { exact: true })).toHaveValue('juno');
});
