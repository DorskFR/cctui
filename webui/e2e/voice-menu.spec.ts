import { expect, test, type Page } from '@playwright/test';
import { nameForVoice, SESSIONS, stubDrawer, visit } from './drawer.fixture';
import { resize, watch } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	launchOptions: { args: ['--use-fake-device-for-media-stream', '--use-fake-ui-for-media-stream', '--js-flags=--liftoff-only'] }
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

const micsOpened = (page: Page) => page.evaluate(() => (globalThis as Spied).mics.length);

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
	await stubDrawer(page, { turns: 3 });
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
	let saved: Record<string, unknown> = { voice: { speed: 1.25, speeds: { juno: 0.75 } } };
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
	return { puts, server, sessions, saved: () => saved };
}

const menu = (page: Page) => page.locator('[data-journey="voice-menu"]');
const openMenu = (page: Page) => page.getByRole('button', { name: 'Voice modes' }).click();
async function openSession(page: Page) {
	await page.goto(`/sessions/${S.id}`);
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	// The drawer slides in, and the menu is placed beside its button.
	await page.waitForTimeout(600);
}

for (const { name, use, small } of [
	{ name: 'phone', use: { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true }, small: { width: 360, height: 640 } },
	{ name: 'desktop', use: { viewport: { width: 1280, height: 844 } }, small: null }
]) {
	test.describe(name, () => {
		test.use(use);

		test('the start sheet, the menu and the bubble say the same, and the default picked is the default', async ({ page }) => {
			test.setTimeout(60_000);
			const { puts, server, sessions } = await setup(page);
			sessions[1].voice_override = { voice: 'juno', speed: 1.5 };
			const shot = async (id: string) => {
				if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}-${id}.png` });
			};
			await openSession(page);
			await openMenu(page);
			await expect(menu(page).getByLabel('Voice', { exact: true })).toHaveValue('juno');
			await expect(menu(page).getByLabel('Speed')).toHaveValue('1.5');
			await shot('drawer-menu');
			await menu(page).getByRole('radio', { name: 'Voice' }).click();
			const sheet = page.locator('dialog[open]:has(#voice-name)');
			await sheet.locator('input').first().fill('Work');
			await page.waitForTimeout(500);
			await shot('sheet');
			await expect(sheet.getByLabel('Voice', { exact: true })).toHaveValue('juno');
			await expect(sheet.getByLabel('Speed')).toHaveValue('1.5');
			await expect(sheet).toContainText('Last used in this session');
			await sheet.getByLabel('Voice', { exact: true }).selectOption('');
			await sheet.getByLabel('Speed').selectOption('0.75');
			await sheet.getByRole('button', { name: 'Start talking' }).click();
			await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening', { timeout: 30_000 });
			await expect.poll(() => puts).toEqual([{ voice: null, speed: 0.75 }]);
			expect(server.modes[0], 'it speaks with the default').toMatchObject({ voice: null });
			await openMenu(page);
			await expect(menu(page).getByLabel('Voice', { exact: true })).toHaveValue('');
			await expect(menu(page).getByLabel('Speed')).toHaveValue('0.75');
			await page.keyboard.press('Escape');

			await visit(page, '/sessions');
			const bubble = page.locator(`[data-journey="voice-bubbles"] [data-session="${S.id}"]`);
			await bubble.getByRole('button').first().click();
			const panel = page.locator('[data-journey="voice-bubbles"]');
			await expect(panel.getByLabel('Speed')).toHaveValue('0.75');
			await expect(panel.getByLabel('Voice', { exact: true })).toHaveValue('');
			await page.waitForTimeout(400);
			await shot('bubble');
		});

		test('voice, speed and microphone are changed during live voice, which goes on', async ({ page }) => {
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
			await expect(speed.locator('option').first()).toHaveText('Default (1.25×)');
			for (const size of small ? [small, use.viewport] : [use.viewport])
				await test.step(`the menu fits at ${size.width}px`, async () => {
					if (small) {
						await page.keyboard.press('Escape');
						await expect(menu(page)).toBeHidden();
						await resize(page, size);
						await openMenu(page);
					}
					const panel = page.locator('[data-journey="voice-controls"] [popover]');
					// It grows as it opens.
					await panel.evaluate((el) => Promise.all(el.getAnimations({ subtree: true }).map((a) => a.finished.catch(() => undefined))));
					const box = (await panel.boundingBox())!;
					expect(box.x).toBeGreaterThanOrEqual(0);
					expect(box.x + box.width).toBeLessThanOrEqual(size.width);
					expect(box.y).toBeGreaterThanOrEqual(0);
					expect(box.y + box.height).toBeLessThanOrEqual(size.height);
					if (size.width !== 1280)
						for (const control of await menu(page).locator('select, [role="radio"], a').all())
							expect((await control.boundingBox())!.height).toBeGreaterThanOrEqual(43.5);
					if (SHOTS) await page.screenshot({ path: `${SHOTS}/voice-menu-${size.width}.png` });
				});

			await voice.selectOption('juno');
			await expect.poll(() => puts).toEqual([{ voice: 'juno', speed: null }]);
			expect(server.modes.at(-1)).toEqual({ type: 'mode', voice: 'juno' });
			await speed.selectOption('1.5');
			await expect.poll(() => puts.at(-1)).toEqual({ voice: 'juno', speed: 1.5 });
			await voice.selectOption('ryan');
			await expect.poll(() => puts.at(-1), 'its speed stays').toEqual({ voice: 'ryan', speed: 1.5 });

			await menu(page).getByLabel('Microphone').selectOption({ index: 1 });
			await expect.poll(() => micsOpened(page), 'the microphone is opened anew').toBe(2);
			await expect.poll(() => openMics(page)).toEqual([true]);
			await expect(menu(page).getByLabel('Speaker')).toBeVisible();
			await expect(menu(page)).not.toContainText(/Echo|This conversation|On this device/);
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/voice-menu-picked-${use.viewport.width}.png` });

			await voice.selectOption('');
			await expect.poll(() => puts.at(-1)).toEqual({ voice: null, speed: 1.5 });
			expect(server.modes.at(-1), 'back on the instance voice').toEqual({ type: 'mode', voice: '' });
			await expect(menu(page), 'only a mode closes it').toBeVisible();
			await page.keyboard.press('Escape');
			await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening');
			expect(server.sockets).toBe(1);
			await expect.poll(() => saved().voice, 'saved a moment later').toMatchObject({ speed: 1.25, micId: expect.any(String) });
			expect(saved().voice).not.toHaveProperty('speeds');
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

test('echo cancelling is one switch in the settings, kept on the device', async ({ page }) => {
	const { saved } = await setup(page);
	await page.goto('/settings/notifications#voice');
	const cancel = page.getByRole('switch', { name: 'Echo cancelling' });
	await expect(cancel).toBeChecked();
	await expect(page.getByText('Playback speed')).toBeVisible();
	await expect(page.getByText(/^Speed for/)).toHaveCount(0);
	await cancel.click({ force: true });
	await page.reload();
	await expect(cancel).not.toBeChecked();
	expect(JSON.stringify(saved())).not.toContain('echo');
});
