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

test.describe('several sessions', () => {
	test.use(SIZES[0].use);
	test('voice moves with the session the user names, on one connection and one microphone', async ({ page }) => {
		const socks = await setup(page, { voice: { multi: true } });
		await goVoice(page, 1);
		expect(new URL(socks[0].ws.url()).searchParams.get('multi')).toBe('true');
		const { id, name } = SESSIONS[4];
		socks[0].ws.send(JSON.stringify({ type: 'session', session_id: id, name }));
		await expect(bubble(page)).toContainText(String(name));
		await expect(bar(page)).toHaveCount(0);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/several-moved.png` });
		await bubble(page).getByRole('button', { name: /^Back to/ }).click();
		await expect(page).toHaveURL(new RegExp(String(id)));
		await expect(bar(page)).toContainText('Listening');
		await expect(bubble(page)).toHaveCount(0);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/several-there.png` });
		expect(socks).toHaveLength(1);
		expect(await mics(page)).toBe(1);
	});

	test('a tap in the bubble moves voice to the session on screen', async ({ page }) => {
		const socks = await setup(page, { voice: { multi: true } });
		const asked: string[] = [];
		await goVoice(page, 1);
		socks[0].ws.onMessage((m) => {
			if (typeof m === 'string' && m.includes('"focus"')) asked.push(JSON.parse(m).session_id);
		});
		await visit(page, '/sessions');
		const here = bubble(page).getByRole('button', { name: 'Talk with the session on screen' });
		await expect(bubble(page)).toBeVisible();
		await expect(here).toHaveCount(0);
		await visit(page, at(4));
		await waitForDrawerOpen(page);
		await expect(here).toBeVisible();
		expect((await here.boundingBox())!.height).toBeGreaterThanOrEqual(44);
		await apart(bubble(page), page.locator('[data-journey="composer"]'));
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/several-tap.png` });
		await here.click();
		await expect.poll(() => asked).toEqual([SESSIONS[4].id]);
		socks[0].ws.send(JSON.stringify({ type: 'session', session_id: SESSIONS[4].id, name: SESSIONS[4].name }));
		await expect(bar(page)).toContainText('Listening');
		await expect(bubble(page)).toHaveCount(0);
	});

	test('it is off until turned on in the settings', async ({ page }) => {
		const socks = await setup(page);
		await page.goto('/settings#voice');
		const toggle = page.getByRole('switch', { name: 'Talk with several sessions (beta)' });
		await toggle.scrollIntoViewIfNeeded();
		await expect(toggle).not.toBeChecked();
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/several-setting.png` });
		await goVoice(page, 1);
		expect(new URL(socks[0].ws.url()).searchParams.has('multi')).toBe(false);
	});
});

const docked = { enabled: true, side: 'right' };
const LAYOUTS: [string, { width: number; height: number }, Record<string, unknown>, string[]][] = [
	['phone list', { width: 390, height: 844 }, {}, ['/sessions', at(4)]],
	['phone with the keyboard open', { width: 390, height: 460 }, {}, [at(4)]],
	['small phone', { width: 360, height: 640 }, {}, ['/sessions', at(4)]],
	['drawer', { width: 1280, height: 844 }, {}, [at(4)]],
	['navigation on top', { width: 1280, height: 844 }, { nav: 'top' }, ['/sessions', at(4)]],
	['conversation docked right', { width: 1440, height: 900 }, { conversationDock: docked }, [at(4), '/settings']],
	['new session docked right', { width: 1440, height: 900 }, { spawnDock: docked }, ['/sessions', at(4)]]
];
for (const [name, viewport, settings, hrefs] of LAYOUTS) {
	test(`the bubble covers no control: ${name}`, async ({ page }) => {
		const socks = await setup(page, { ...settings, toastPosition: 'bottom-right' });
		await page.setViewportSize(viewport);
		await goVoice(page, 1);
		for (const href of hrefs) {
			await visit(page, href);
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

test('in tiles the bubble keeps to the bottom right, over the last row of composers', async ({ page }) => {
	test.setTimeout(90_000);
	await setup(page);
	await page.setViewportSize({ width: 1440, height: 900 });
	await goVoice(page, 29);
	await visit(page, '/sessions');
	await page.getByRole('radio', { name: 'tiles' }).click();
	const counts = new Set<number>();
	for (const viewport of [
		{ width: 1280, height: 844 },
		{ width: 1440, height: 900 },
		{ width: 1700, height: 900 },
		{ width: 1920, height: 1080 },
		{ width: 2560, height: 1440 }
	]) {
		await page.setViewportSize(viewport);
		await page.waitForTimeout(500);
		const tiles = page.locator('[data-journey="session-tiles"] .tile');
		counts.add(await tiles.count());
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/tiles-${await tiles.count()}-${viewport.width}.png` });
		const box = (await bubble(page).boundingBox())!;
		const composers = await page
			.locator('[data-journey="composer"]')
			.evaluateAll((els) => els.map((e) => e.getBoundingClientRect().toJSON()));
		const last = Math.max(...composers.map((c) => c.bottom));
		const top = Math.min(...composers.filter((c) => c.bottom > last - 8).map((c) => c.top));
		expect(top - (box.y + box.height)).toBeGreaterThanOrEqual(0);
		expect(top - (box.y + box.height)).toBeLessThan(24);
		expect(viewport.width - (box.x + box.width)).toBeLessThan(24);
		// What scrolls (the messages) can be brought out from under it; the rest cannot.
		const covered = await tiles.locator('button, textarea').evaluateAll(
			(els, b) =>
				els
					.filter((e) => !e.closest('.conv'))
					.map((e) => ({ name: e.getAttribute('aria-label') ?? e.textContent, r: e.getBoundingClientRect() }))
					.filter(({ r }) => r.width && r.right > b.x && r.x < b.x + b.width && r.bottom > b.y && r.y < b.y + b.height)
					.map(({ name }) => name),
			box
		);
		expect(covered).toEqual([]);
	}
	expect([...counts].sort((a, b) => a - b)).toEqual(expect.arrayContaining([2, 3, 4]));
});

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
	test.setTimeout(60_000);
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

test('dictating in another session is not heard by the live one', async ({ page }) => {
	const socks = await setup(page);
	await page.route('**/api/v1/voice/transcribe', (r) => r.fulfill({ json: { text: 'dictated words' } }));
	await page.setViewportSize({ width: 1280, height: 844 });
	await goVoice(page, 1);
	await visit(page, at(4));
	await waitForDrawerOpen(page);
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('menuitemcheckbox', { name: 'Mic' }).click();
	await expect(page.locator('[data-journey="voice-recording"]')).toBeVisible();
	await expect(bubble(page)).toContainText('Paused');
	const before = socks[0].audio;
	// The fake microphone beeps every second, loud enough for the detector.
	await page.waitForTimeout(4000);
	expect(socks[0].audio).toBe(before);
	await page.locator('[data-journey="voice-controls"] > button').first().click();
	await expect(page.locator('[data-journey="composer"] textarea')).toHaveValue(/dictated words/);
	await expect(bubble(page)).toContainText('Listening');
});

test('the bubble leaves a save bar, and the end of a page, in reach', async ({ page }) => {
	await setup(page);
	await page.setViewportSize({ width: 1280, height: 800 });
	await goVoice(page, 1);
	await visit(page, '/context');
	await page.getByRole('button', { name: 'New entry' }).first().click();
	await page.getByRole('textbox').last().fill('a');
	const save = page.locator('[data-journey="save-bar"]');
	await expect(save).toBeVisible();
	await page.waitForTimeout(400);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/save-bar.png` });
	await apart(bubble(page), save);

	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto(at(1));
	await startVoice(page);
	await visit(page, '/settings');
	await expect(bubble(page)).toBeVisible();
	await page.waitForTimeout(400);
	await page.evaluate(() => scrollTo(0, document.documentElement.scrollHeight));
	await page.waitForTimeout(300);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/page-end.png` });
	const end = await page
		.locator('main button:visible, main select:visible, main input:visible')
		.evaluateAll((els) => Math.max(...els.map((e) => e.getBoundingClientRect().bottom)));
	expect(end).toBeLessThanOrEqual((await bubble(page).boundingBox())!.y);
});

test('a double tap on the bubble presses nothing beneath it', async ({ page }) => {
	await setup(page);
	await page.setViewportSize({ width: 390, height: 844 });
	for (const name of ['Leave voice mode', /^Back to/]) {
		await goVoice(page, 1);
		await visit(page, '/sessions');
		const b = (await bubble(page).getByRole('button', { name }).boundingBox())!;
		const [x, y] = [b.x + b.width / 2, b.y + b.height / 2];
		await page.mouse.click(x, y);
		await page.waitForTimeout(60);
		await page.mouse.click(x, y);
		await page.waitForTimeout(800);
		expect(new URL(page.url()).pathname).toBe(typeof name === 'string' ? '/sessions' : at(1));
	}
});

test('the bubble follows a rename, and voice ends with its session', async ({ page }) => {
	test.setTimeout(180_000);
	const socks = await setup(page);
	const row = { ...SESSIONS[1] };
	let gone = false;
	const rows = () => SESSIONS.filter((s) => s.id !== row.id).concat(gone ? [] : [row]);
	await page.route(/\/api\/v1\/sessions(\?|$)/, (r) => r.fulfill({ json: { sessions: rows(), total: 30 } }));
	await page.route(`**/api/v1/sessions/${row.id}`, (r) =>
		gone ? r.fulfill({ status: 404, json: { error: 'not found' } }) : r.fulfill({ json: row })
	);
	await page.setViewportSize({ width: 1280, height: 844 });
	await goVoice(page, 1);
	await visit(page, '/settings');
	const refetch = () => page.evaluate(() => dispatchEvent(new Event('online')));
	row.name = 'a better name';
	await visit(page, '/sessions');
	await refetch();
	await expect(bubble(page)).toContainText('a better name', { timeout: 70_000 });
	gone = true;
	await visit(page, '/settings');
	await visit(page, '/sessions');
	await expect(bubble(page)).toHaveCount(0, { timeout: 70_000 });
	await expect(page.locator('.toaster-host .toast')).toContainText('a better name');
	await expect.poll(() => mics(page)).toBe(0);
	expect(socks).toHaveLength(1);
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

const SHEET = 'dialog[data-tsu="Modal"][open]';
const pressable = (b: Locator) =>
	b.evaluate((el) => {
		const r = el.getBoundingClientRect();
		return el.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
	});

for (const [name, viewport] of [
	['phone', { width: 390, height: 844 }],
	['small phone with the keyboard open', { width: 360, height: 420 }],
	['desktop', { width: 1280, height: 844 }]
] as const) {
	test(`a sheet that covers voice can still mute it: ${name}`, async ({ page }) => {
		await setup(page);
		await page.setViewportSize(viewport);
		await goVoice(page, 1);
		await visit(page, '/sessions');
		await expect(bubble(page)).toBeVisible();
		await page.getByRole('button', { name: 'New session' }).first().click();
		const sheet = page.locator(SHEET);
		const mute = sheet.getByRole('button', { name: 'Mute microphone' });
		await expect(mute).toBeVisible();
		await page.waitForTimeout(500);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/sheet-${name}.png`.replaceAll(' ', '-') });
		const close = sheet.getByRole('button', { name: 'Close dialog' });
		await apart(mute, close);
		expect([await pressable(mute), await pressable(close)]).toEqual([true, true]);
		await mute.click();
		await expect.poll(() => mics(page)).toBe(0);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/sheet-${name}-muted.png`.replaceAll(' ', '-') });
		await sheet.getByRole('button', { name: 'Unmute microphone' }).click();
		await expect.poll(() => mics(page)).toBe(1);
		await close.click();
		await expect(sheet).toHaveCount(0);
		await expect(page.locator('[data-journey="voice-modal-mute"]')).toHaveCount(0);
		await bubble(page).getByRole('button', { name: 'Leave voice mode' }).click();
		await page.getByRole('button', { name: 'New session' }).first().click();
		await expect(sheet).toBeVisible();
		await expect(page.locator('[data-journey="voice-modal-mute"]')).toHaveCount(0);
	});
}

test('the notifications panel can mute too, and the button goes away with voice', async ({ page }) => {
	await setup(page);
	await page.setViewportSize({ width: 390, height: 844 });
	await goVoice(page, 1);
	await visit(page, '/sessions');
	await page.getByRole('button', { name: 'Notifications' }).first().click();
	const sheet = page.locator('dialog[open]');
	const mute = sheet.getByRole('button', { name: 'Mute microphone' });
	await expect(mute).toBeVisible();
	await page.waitForTimeout(500);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/sheet-notifications.png` });
	expect(await pressable(mute)).toBe(true);
	for (const other of await sheet.locator('.nc-head button').all()) {
		if ((await other.getAttribute('aria-label')) !== 'Mute microphone') await apart(mute, other);
	}
	await mute.click();
	await expect.poll(() => mics(page)).toBe(0);
	await page.evaluate(() =>
		dispatchEvent(new CustomEvent('cctui:live-voice-command', { detail: { command: 'stop' } }))
	);
	await expect(page.locator('[data-journey="voice-modal-mute"]')).toHaveCount(0);
});

test('muted means no microphone: while voice starts, and through a change of mode', async ({ page }) => {
	await setup(page);
	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto(at(1));
	const mode = async (name: string) => {
		await page.getByRole('button', { name: 'Voice modes' }).click();
		await page.getByRole('menuitemcheckbox', { name }).click();
	};
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	await page.waitForTimeout(600);
	await mode('Voice');
	await page.getByRole('button', { name: 'Mute microphone' }).click();
	await expect(bar(page)).toContainText('Muted', { timeout: 30_000 });
	await page.waitForTimeout(3000);
	expect(await mics(page)).toBe(0);
	for (const name of ['Whisper', 'Voice']) {
		await mode(name);
		await page.waitForTimeout(3000);
		await expect(bar(page)).toContainText('Muted');
		expect(await mics(page)).toBe(0);
	}
	await page.getByRole('button', { name: 'Unmute microphone' }).click();
	await expect.poll(() => mics(page)).toBe(1);
});

test('a connection that goes silent without closing is replaced, muted or not', async ({ page }) => {
	test.setTimeout(75_000);
	const socks = await setup(page);
	let network = true;
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		const sock: Sock = { session: '', ws, open: true, audio: 0 };
		socks.push(sock);
		ws.onMessage((m) => {
			if (typeof m !== 'string') sock.audio++;
			else if (!network) return;
			else if (m.includes('"resume"')) ws.send(JSON.stringify({ type: 'resumed', utterances: 0 }));
			else if (m.includes('"ping"')) ws.send(JSON.stringify({ type: 'pong' }));
		});
		ws.onClose(() => {
			sock.open = false;
		});
	});
	await page.setViewportSize({ width: 390, height: 844 });
	await goVoice(page, 1);
	await visit(page, '/settings');
	await page.waitForTimeout(6000);
	expect(socks).toHaveLength(1);
	network = false;
	await expect(bubble(page)).toContainText('Reconnecting', { timeout: 13_000 });
	network = true;
	await expect(bubble(page)).toContainText('Listening', { timeout: 15_000 });
	await bubble(page).getByRole('button', { name: 'Mute microphone' }).click();
	const before = socks.length;
	network = false;
	await page.waitForTimeout(500);
	await page.evaluate(() => dispatchEvent(new Event('online')));
	await expect(bubble(page)).toContainText('Reconnecting', { timeout: 5000 });
	network = true;
	await expect(bubble(page)).toContainText('Muted', { timeout: 15_000 });
	expect(socks.length).toBeGreaterThan(before);
	expect(await mics(page)).toBe(0);
});

test('a reply whose connection drops is read once, not again from the start', async ({ page }) => {
	await setup(page);
	const reply = ['The first sentence.', 'The second sentence.', 'The third sentence.'];
	const read: string[] = [];
	let connections = 0;
	/** As the server does it: a new connection gets the finished message and
	 *  leaves out what the browser says it has. */
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		const nth = ++connections;
		ws.onMessage((m) => {
			if (typeof m !== 'string') return;
			const msg = JSON.parse(m) as { type: string; heard?: string };
			if (msg.type === 'ping') ws.send(JSON.stringify({ type: 'pong' }));
			if (msg.type !== 'resume') return;
			ws.send(JSON.stringify({ type: 'resumed', utterances: 0 }));
			const lines = nth === 1 ? reply.slice(0, 2) : reply.filter((line) => !msg.heard?.includes(line));
			for (const [i, text] of lines.entries()) {
				read.push(text);
				ws.send(JSON.stringify({ type: 'speak_start', line_id: `1-${i + 1}`, text }));
				ws.send(REPLY);
				ws.send(JSON.stringify({ type: 'speak_end', line_id: `1-${i + 1}` }));
			}
			if (nth === 1) setTimeout(() => void ws.close(), 3000);
		});
	});
	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto(at(1));
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	await page.waitForTimeout(600);
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('menuitemcheckbox', { name: 'Voice' }).click();
	await expect.poll(() => connections, { timeout: 30_000 }).toBe(2);
	await expect.poll(() => read.at(-1)).toBe(reply[2]);
	expect(read).toEqual(reply);
});
