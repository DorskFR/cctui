import { expect, test, type Locator, type Page, type WebSocketRoute } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { SESSIONS, stubDrawer, waitForDrawerOpen } from './drawer.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;
const REPLY = readFileSync(new URL('./fixtures/voice/reply.mp3', import.meta.url));

test.use({
	permissions: ['microphone', 'clipboard-read', 'clipboard-write'],
	launchOptions: {
		args: [
			'--use-fake-device-for-media-stream',
			'--use-fake-ui-for-media-stream',
			'--autoplay-policy=no-user-gesture-required'
		]
	}
});
test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

type Sock = { session: string; ws: WebSocketRoute; open: boolean; audio: number };
type Heard = { active: boolean; status: string; muted: boolean; sessionId: string | null };
type Spied = typeof globalThis & { mics: MediaStreamTrack[]; states: Heard[] };

async function setup(page: Page, settings: Record<string, unknown> = {}) {
	await page.addInitScript(() => {
		const g = globalThis as Spied;
		g.mics = [];
		g.states = [];
		addEventListener('cctui:live-voice', (e) => g.states.push((e as CustomEvent).detail));
		const open = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
		navigator.mediaDevices.getUserMedia = async (c) => {
			const stream = await open(c);
			g.mics.push(...stream.getAudioTracks());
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
				tts_format: 'mp3'
			}
		})
	);
	await page.route('**/api/v1/settings', (route) => route.fulfill({ json: { data: settings } }));
	await page.route('**/config.js', (route) =>
		route.fulfill({
			contentType: 'text/javascript',
			body: "window.CCTUI_CONFIG = { feedback: { endpoint: 'https://feedback.invalid' } };"
		})
	);
	const socks: Sock[] = [];
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		const sock: Sock = {
			session: new URL(ws.url()).searchParams.get('session') ?? '',
			ws,
			open: true,
			audio: 0
		};
		socks.push(sock);
		ws.onMessage((m) => {
			if (typeof m !== 'string') sock.audio++;
		});
		ws.onClose(() => {
			sock.open = false;
		});
	});
	return socks;
}

const at = (i: number) => `/sessions/${SESSIONS[i].id}`;
const bubble = (page: Page) => page.locator('[data-journey="voice-bubble"]');
const bar = (page: Page) => page.locator('[data-journey="voice-live"]');
const mics = (page: Page) =>
	page.evaluate(() => (globalThis as Spied).mics.filter((t) => t.readyState === 'live').length);

async function goVoice(page: Page, i: number) {
	await page.goto(at(i));
	// A docked conversation has no drawer to wait for.
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	await page.waitForTimeout(600);
	await startVoice(page);
}

async function startVoice(page: Page) {
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('menuitemcheckbox', { name: 'Voice' }).click();
	await expect(bar(page)).toContainText('Listening', { timeout: 30_000 });
}

/** A navigation inside the app, as a link does it: no page load. */
const visit = (page: Page, href: string) =>
	page.evaluate((to) => {
		const a = document.createElement('a');
		a.href = to;
		document.body.append(a);
		a.click();
		a.remove();
	}, href);

async function apart(a: Locator, b: Locator) {
	const [x, y] = [(await a.boundingBox())!, (await b.boundingBox())!];
	const over =
		Math.min(x.x + x.width, y.x + y.width) - Math.max(x.x, y.x) > 0 &&
		Math.min(x.y + x.height, y.y + y.height) - Math.max(x.y, y.y) > 0;
	expect(over, `${JSON.stringify(x)} over ${JSON.stringify(y)}`).toBe(false);
}

const SIZES = [
	{ name: 'phone', use: { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true } },
	{ name: 'desktop', use: { viewport: { width: 1280, height: 844 } } }
];

for (const { name, use } of SIZES) {
	test.describe(name, () => {
		test.use(use);
		const shot = async (page: Page, id: string) => {
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}-${id}.png` });
		};

		test('voice goes on when its session is left, and the bubble leads back to it', async ({ page }) => {
			const socks = await setup(page);
			await goVoice(page, 1);
			await expect(bubble(page)).toHaveCount(0);

			for (const [href, id] of [
				['/sessions', 'list'],
				[at(4), 'other-session'],
				['/settings', 'settings'],
				['/accounts', 'accounts']
			]) {
				await visit(page, href);
				await expect(bubble(page)).toBeVisible();
				await expect(bubble(page)).toContainText(String(SESSIONS[1].name));
				await expect(bubble(page)).toContainText('Listening');
				if (id === 'other-session') {
					await waitForDrawerOpen(page);
					await expect(bar(page)).toHaveCount(0);
					await apart(bubble(page), page.locator('[data-journey="composer"]'));
				}
				await shot(page, id);
				const box = (await bubble(page).boundingBox())!;
				expect(box.x).toBeGreaterThanOrEqual(0);
				expect(box.x + box.width).toBeLessThanOrEqual(use.viewport.width);
				for (const b of await bubble(page).getByRole('button').all()) {
					expect((await b.boundingBox())!.height).toBeGreaterThanOrEqual(name === 'phone' ? 44 : 32);
				}
			}
			expect(socks).toHaveLength(1);
			expect(socks[0]).toMatchObject({ session: SESSIONS[1].id, open: true });
			expect(await mics(page)).toBe(1);

			await bubble(page).getByRole('button', { name: 'Mute microphone' }).click();
			await expect(bubble(page)).toContainText('Muted');
			await expect.poll(() => mics(page)).toBe(0);
			await shot(page, 'muted');
			await bubble(page).getByRole('button', { name: /^Back to/ }).click();
			await waitForDrawerOpen(page);
			await expect(bar(page)).toContainText('Muted');
			await expect(bubble(page)).toHaveCount(0);
			await page.getByRole('button', { name: 'Unmute microphone' }).click();
			await expect.poll(() => mics(page)).toBe(1);

			await visit(page, '/sessions');
			await bubble(page).getByRole('button', { name: 'Leave voice mode' }).click();
			await expect(bubble(page)).toHaveCount(0);
			await expect.poll(() => mics(page)).toBe(0);
			await expect.poll(() => socks[0].open).toBe(false);
		});
	});
}

const docked = { enabled: true, side: 'right' };
const LAYOUTS: [string, { width: number; height: number }, Record<string, unknown>, string[]][] = [
	['phone list', { width: 390, height: 844 }, {}, ['/sessions', at(4)]],
	['phone with the keyboard open', { width: 390, height: 460 }, {}, [at(4)]],
	['small phone', { width: 360, height: 640 }, {}, ['/sessions', at(4)]],
	['drawer', { width: 1280, height: 844 }, {}, [at(4)]],
	['navigation on top', { width: 1280, height: 844 }, { nav: 'top' }, ['/sessions', at(4)]],
	['conversation docked right', { width: 1440, height: 900 }, { conversationDock: docked }, [at(4), '/settings']],
	['tiles', { width: 1440, height: 900 }, {}, ['/sessions']],
	['new session docked right', { width: 1440, height: 900 }, { spawnDock: docked }, ['/sessions', at(4)]]
];
for (const [name, viewport, settings, hrefs] of LAYOUTS) {
	test(`the bubble covers no control: ${name}`, async ({ page }) => {
		const socks = await setup(page, { ...settings, toastPosition: 'bottom-right' });
		await page.setViewportSize(viewport);
		// Session 29 is on no tile: the first nine are.
		await goVoice(page, name === 'tiles' ? 29 : 1);
		for (const href of hrefs) {
			await visit(page, href);
			if (name === 'tiles') await page.getByRole('radio', { name: 'tiles' }).click();
			await expect(bubble(page)).toBeVisible();
			await page.waitForTimeout(600);
			socks[0].ws.send(JSON.stringify({ type: 'error', message: `speech failed at ${href}` }));
			const toast = page.locator('.toaster-host .toast').last();
			await expect(toast).toBeVisible();
			await page.waitForTimeout(400);
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/layout-${name}-${hrefs.indexOf(href)}.png`.replaceAll(' ', '-') });
			await apart(bubble(page), toast);
			const launcher = page.locator('.feedback button').first();
			await expect(launcher).toBeAttached();
			await apart(bubble(page), launcher);
			for (const other of await page.locator('[data-journey="composer"], .nav.bar').all()) {
				if (await other.isVisible()) await apart(bubble(page), other);
			}
			const box = (await bubble(page).boundingBox())!;
			expect(box.y).toBeGreaterThan(0);
			for (const b of await bubble(page).getByRole('button').all()) {
				const c = (await b.boundingBox())!;
				expect(
					await b.evaluate(
						(el, [x, y]) => el.contains(document.elementFromPoint(x, y)),
						[c.x + c.width / 2, c.y + c.height / 2]
					)
				).toBe(true);
			}
		}
	});
}

test('nothing in the conversation but its own controls ends voice', async ({ page }) => {
	const socks = await setup(page);
	await page.setViewportSize({ width: 1280, height: 844 });
	await goVoice(page, 1);
	const conversation = page.locator('[data-journey="conversation"]');
	for (const label of ['Copy as Markdown', 'Quote reply', 'Read aloud', 'Save as image']) {
		const action = conversation.getByRole('button', { name: label }).last();
		await action.scrollIntoViewIfNeeded();
		await action.click({ force: true });
		await expect(bar(page)).toBeVisible();
	}
	await conversation.getByRole('button', { name: 'More actions' }).click();
	await page.keyboard.press('Escape');
	await page.mouse.click(60, 500);
	await expect(page.locator('[data-journey="composer"]')).toHaveCount(0);
	await expect(bubble(page)).toContainText('Listening');
	expect(socks).toHaveLength(1);
	expect(socks[0].open).toBe(true);
});

test('starting voice in a second session moves it there: one socket, one microphone', async ({ page }) => {
	const socks = await setup(page);
	await page.setViewportSize({ width: 1280, height: 844 });
	await goVoice(page, 1);
	await visit(page, at(4));
	await waitForDrawerOpen(page);
	await startVoice(page);
	await expect(bubble(page)).toHaveCount(0);
	await expect.poll(() => mics(page)).toBe(1);
	// The first one stays a moment, for what was just said there to be delivered.
	await expect
		.poll(() => socks.filter((s) => s.open).map((s) => s.session), { timeout: 25_000 })
		.toEqual([SESSIONS[4].id]);
	const states = await page.evaluate(() => (globalThis as Spied).states);
	expect(states.slice(states.findIndex((s) => s.active)).every((s) => s.active)).toBe(true);
	expect(states.at(-1)).toMatchObject({ active: true, status: 'listening', sessionId: SESSIONS[4].id });
	await visit(page, at(1));
	await expect(bubble(page)).toContainText(String(SESSIONS[4].name));
});

test('a reply keeps playing in the bubble, and a lost connection comes back', async ({ page }) => {
	const socks = await setup(page);
	await page.setViewportSize({ width: 390, height: 844 });
	await goVoice(page, 1);
	await visit(page, '/settings');
	const tell = (msg: object) => socks[0].ws.send(JSON.stringify(msg));
	tell({ type: 'state', state: 'speaking' });
	tell({ type: 'speak_start', line_id: '1-1', text: 'reply' });
	socks[0].ws.send(REPLY);
	tell({ type: 'speak_end', line_id: '1-1' });
	tell({ type: 'state', state: 'listening' });
	await expect(bubble(page)).toContainText('Speaking');
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/phone-speaking.png` });
	await visit(page, '/accounts');
	await expect(bubble(page)).toContainText('Speaking');
	await expect(bubble(page)).toContainText('Listening', { timeout: 15_000 });

	await socks[0].ws.close();
	await expect(bubble(page)).toContainText('Reconnecting');
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/phone-reconnecting.png` });
	await expect(bubble(page)).toContainText('Listening');
	expect(socks.map((s) => s.session)).toEqual([SESSIONS[1].id, SESSIONS[1].id]);
	expect(await mics(page)).toBe(1);
	const states = await page.evaluate(() => (globalThis as Spied).states);
	expect(states.slice(states.findIndex((s) => s.active)).every((s) => s.active)).toBe(true);
	expect(states.map((s) => s.status)).toContain('reconnecting');
});

test('a native shell can mute and stop voice, and is told', async ({ page }) => {
	await setup(page);
	await goVoice(page, 1);
	const command = (name: string) =>
		page.evaluate(
			(c) => dispatchEvent(new CustomEvent('cctui:live-voice-command', { detail: { command: c } })),
			name
		);
	const last = () => page.evaluate(() => (globalThis as Spied).states.at(-1));
	await command('mute');
	await expect.poll(last).toMatchObject({ active: true, muted: true });
	await command('mute');
	await expect(bar(page)).toContainText('Muted');
	await command('unmute');
	await expect.poll(last).toMatchObject({ active: true, muted: false });
	await command('stop');
	await expect.poll(last).toMatchObject({ active: false, sessionId: null });
	await expect(bar(page)).toHaveCount(0);
});
