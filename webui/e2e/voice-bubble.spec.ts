import { expect, test, type Locator, type Page, type WebSocketRoute } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { nameForVoice, SESSIONS, stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { resize } from './tiles.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;
const REPLY = readFileSync(new URL('./fixtures/voice/reply.mp3', import.meta.url));

test.use({
	permissions: ['microphone', 'clipboard-read', 'clipboard-write'],
	launchOptions: {
		args: [
			'--use-fake-device-for-media-stream',
			'--use-fake-ui-for-media-stream',
			'--autoplay-policy=no-user-gesture-required',
			// Every page compiles the speech detector anew: once and quickly is enough here.
			'--js-flags=--liftoff-only'
		]
	}
});
test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

type Sock = { session: string; ws: WebSocketRoute; open: boolean; audio: number };
type Heard = { active: boolean; status: string; muted: boolean; sessionId: string | null };
type Spied = typeof globalThis & { mics: MediaStreamTrack[]; states: Heard[] };

const call = (i: number, name: string, color = 0) => ({ id: SESSIONS[i].id, name, color });
const WORK = call(1, 'Work');

/** The fake microphone beeps every second, which holds back replies and keeps a
 *  connection open after voice is left. It is silent here unless `beeps`. */
async function setup(page: Page, settings: Record<string, unknown> = {}, sessions = [WORK], beeps = false) {
	await page.addInitScript((heard) => {
		const g = globalThis as Spied;
		g.mics = [];
		g.states = [];
		addEventListener('cctui:live-voice', (e) => g.states.push((e as CustomEvent).detail));
		const open = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
		navigator.mediaDevices.getUserMedia = async (c) => {
			const stream = await open(c);
			for (const track of stream.getAudioTracks()) track.enabled = heard;
			g.mics.push(...stream.getAudioTracks());
			return stream;
		};
	}, beeps);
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
	const data = { ...settings, voice: { sessions, ...(settings.voice as object) } };
	await page.route('**/api/v1/settings', (route) => route.fulfill({ json: { data } }));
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
/** The one the user is talking to. */
const bubble = (page: Page) => page.locator('[data-journey="voice-bubbles"] .current');
const named = (page: Page, i: number) => page.locator(`[data-journey="voice-bubbles"] [data-session="${SESSIONS[i].id}"]`);
const speech = (page: Page) => page.locator('[data-journey="voice-bubbles"] .speech:not([data-tsu])');
const subtitles = (page: Page) => page.locator('[data-journey="voice-subtitles"]');
const says = (page: Page, status: string, timeout = 5000) =>
	expect(bubble(page).getByRole('button')).toHaveAccessibleName(new RegExp(status), { timeout });
async function menu(page: Page, item: string) {
	await bubble(page).getByRole('button').click();
	await speech(page).getByRole('button', { name: item }).click();
}
const bar = (page: Page) => page.locator('[data-journey="voice-live"]');
const mics = (page: Page) =>
	page.evaluate(() => (globalThis as Spied).mics.filter((t) => t.readyState === 'live').length);

const PLACED = '[data-journey="voice-bubbles"] [data-session], [data-journey="composer"], .nav.bar, .panel';

/** Resolves once everything `selector` matches has stood still for five frames
 *  with no finite animation left on it. A toast's own time bar is one, so only
 *  what is asked for counts; the wave of live voice never rests. */
const still = (page: Page, selector = PLACED) =>
	page.evaluate(async (sel) => {
		let [same, prev] = [0, ''];
		for (let i = 0; i < 600; i++) {
			const all = [...document.querySelectorAll(sel)];
			const moving = all.some((el) =>
				el.getAnimations({ subtree: true }).some(
					(a) =>
						a.playState === 'running' &&
						a.effect?.getComputedTiming().endTime !== Infinity &&
						!(a.effect as KeyframeEffect).target?.closest('[data-journey="voice-live"]')
				)
			);
			const now = JSON.stringify(all.map((el) => el.getBoundingClientRect()));
			same = !moving && now === prev ? same + 1 : 0;
			if (same === 5) return;
			prev = now;
			await new Promise((done) => requestAnimationFrame(done));
		}
		throw new Error(`${sel} never came to rest`);
	}, selector);

async function open(page: Page, i: number) {
	await page.goto(at(i));
	// A docked conversation has no drawer to wait for.
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	await still(page);
}

async function goVoice(page: Page, i: number) {
	await open(page, i);
	await startVoice(page);
}

async function startVoice(page: Page) {
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('radio', { name: 'Voice' }).click();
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

		test('a session is given its short name once; voice goes on when it is left, and the bubble leads back to it', async ({ page }) => {
			test.setTimeout(90_000);
			const socks = await setup(page, {}, []);
			const saved: { voice?: { sessions: { name: string }[] } }[] = [];
			await page.route('**/api/v1/settings', (route) => {
				if (route.request().method() === 'PUT') saved.push(route.request().postDataJSON().data);
				return route.fulfill({ json: { data: saved.at(-1) ?? {} } });
			});
			await open(page, 1);
			await page.getByRole('button', { name: 'Voice modes' }).click();
			await page.getByRole('radio', { name: 'Voice' }).click();
			const sheet = page.locator('dialog[open]');
			await sheet.locator('#voice-name input').first().fill('Work');
			await expect(sheet).toContainText('Sentences often begin with this word');
			await still(page, 'dialog[open]');
			await shot(page, 'name');
			expect(socks).toHaveLength(0);
			await sheet.getByRole('button', { name: 'Start talking' }).click();
			await expect(bar(page)).toContainText('Listening', { timeout: 30_000 });
			await expect.poll(() => saved.at(-1)?.voice?.sessions.map((s) => s.name)).toEqual(['Work']);

			await expect(bubble(page)).toBeVisible();

			for (const [href, id] of [
				['/sessions', 'list'],
				[at(4), 'other-session'],
				['/settings', 'settings'],
				['/accounts', 'accounts']
			]) {
				await visit(page, href);
				await says(page, 'Work: .*Listening');
				if (id === 'other-session') {
					await waitForDrawerOpen(page);
					await expect(bar(page)).toHaveCount(0);
					await apart(bubble(page), page.locator('[data-journey="composer"]'));
				}
				await shot(page, id);
				const box = (await bubble(page).boundingBox())!;
				expect(box.x).toBeGreaterThanOrEqual(0);
				expect(box.x + box.width).toBeLessThanOrEqual(use.viewport.width);
			}
			expect(socks).toHaveLength(1);
			expect(socks[0]).toMatchObject({ session: SESSIONS[1].id, open: true });
			expect(await mics(page)).toBe(1);

			await menu(page, 'Mute microphone');
			await says(page, 'Muted');
			await expect.poll(() => mics(page)).toBe(0);
			await shot(page, 'muted');
			await bubble(page).getByRole('button').click();
			await expect(speech(page)).toBeVisible();
			await still(page, '[data-journey="voice-bubbles"] .speech:not([data-tsu])');
			for (const b of await speech(page).getByRole('button').all()) {
				expect((await b.boundingBox())!.height).toBeGreaterThanOrEqual(44);
			}
			await shot(page, 'menu');
			await speech(page).getByRole('button', { name: 'Open session' }).click();
			await waitForDrawerOpen(page);
			await expect(bar(page)).toContainText('Muted');
			await menu(page, 'Unmute microphone');
			await expect.poll(() => mics(page)).toBe(1);

			await visit(page, '/sessions');
			await menu(page, 'End voice');
			await expect(page.locator('[data-journey="voice-bubbles"]')).toHaveCount(0);
			await expect.poll(() => mics(page)).toBe(0);
			// It stays a moment, for what was just said to be delivered.
			await expect.poll(() => socks[0].open, { timeout: 25_000 }).toBe(false);
		});

		test('one button stops the reading on every page, and the agent works on', async ({ page }) => {
			const socks = await setup(page, { voice: { bargeIn: true } }, [WORK, call(4, 'Home', 1)]);
			const asked: string[] = [];
			await goVoice(page, 1);
			const { ws } = socks[0];
			ws.onMessage((m) => {
				if (typeof m === 'string') asked.push(JSON.parse(m).type);
			});
			const tell = (msg: object) => ws.send(JSON.stringify(msg));
			const say = (line_id: string) => {
				tell({ type: 'speak_start', line_id, text: 'Two things are left. '.repeat(4), session_id: WORK.id });
				ws.send(REPLY);
				tell({ type: 'speak_end', line_id });
			};
			const stop = page.locator('[data-journey="voice-stop"]').getByRole('button', { name: 'Stop reading' });
			await expect(stop).toHaveCount(0);
			for (const [turn, path] of [at(1), at(7), '/settings'].entries()) {
				await visit(page, path);
				for (const i of [1, 2, 3, 4]) say(`${2 * turn + 1}.${i}`);
				await expect(bubble(page)).toHaveClass(/speaking/, { timeout: 15_000 });
				await expect(stop).toBeInViewport({ ratio: 1 });
				expect((await stop.boundingBox())!.height).toBeGreaterThanOrEqual(43.9);
				if (path !== '/settings') await apart(stop, page.locator('[data-journey="composer"]'));
				await shot(page, `stop-${turn}`);
				await stop.click();
				await expect(stop).toHaveCount(0, { timeout: 1000 });
				await expect.poll(() => asked.filter((type) => type === 'skip').length).toBe(turn + 1);
			}
			expect(asked).not.toContain('interrupt');
			expect(socks[0].open).toBe(true);
			await expect(bubble(page)).toBeVisible();
		});

		test('three sessions: a tap, a spoken switch, an unclear call', async ({ page }) => {
			const socks = await setup(page, {}, [WORK, call(4, 'Home', 1), call(7, 'Nova', 2)]);
			const asked: { type: string; session_id?: string; sessions?: { name: string }[] }[] = [];
			await goVoice(page, 1);
			const { ws } = socks[0];
			ws.onMessage((m) => {
				if (typeof m === 'string') asked.push(JSON.parse(m));
			});
			const tell = (msg: object) => ws.send(JSON.stringify(msg));
			const say = async (text: string, session_id: string, line_id: string) => {
				tell({ type: 'speak_start', line_id, text, session_id });
				ws.send(REPLY);
				tell({ type: 'speak_end', line_id });
			};
			expect(new URL(ws.url()).searchParams.get('multi')).toBe('true');
			tell({ type: 'transcript', text: 'What is left before the release?' });
			await expect(subtitles(page)).toHaveText('What is left before the release?');
			await expect(speech(page)).toHaveCount(0);
			await apart(subtitles(page), page.locator('[data-journey="composer"]'));
			await shot(page, 'said');
			tell({ type: 'delivered', utterances: 1, sent: true });
			await expect(subtitles(page)).toHaveCount(0);
			await say(`Two things are left. ${'The review has one open comment about the page size. '.repeat(6)}`, WORK.id, '1-1');
			// Its conversation is open: what is read aloud is there already.
			await expect(bubble(page)).toHaveClass(/speaking/, { timeout: 15_000 });
			await expect(speech(page)).toHaveCount(0);
			await visit(page, at(7));
			await waitForDrawerOpen(page);
			tell({ type: 'transcript', text: 'And what comes after that?' });
			await expect(subtitles(page)).toHaveText('Work: And what comes after that?');
			await shot(page, 'said-elsewhere');
			await say(`Two things are left. ${'The review has one open comment about the page size. '.repeat(6)}`, WORK.id, '1-2');
			await expect(speech(page)).toContainText('Two things are left.', { timeout: 15_000 });
			const box = (await speech(page).boundingBox())!;
			expect(box.width).toBeLessThanOrEqual(280);
			expect(box.height).toBeLessThanOrEqual(160);
			await apart(speech(page), bubble(page));
			await apart(speech(page), page.locator('[data-journey="composer"]'));
			await shot(page, 'speaks');
			await visit(page, at(1));
			await expect(speech(page)).toHaveCount(0);

			tell({ type: 'waiting', sessions: [SESSIONS[4].id] });
			await expect(named(page, 4).getByRole('button')).toHaveAccessibleName(/Home has a new answer/);
			await shot(page, 'new');
			await named(page, 4).getByRole('button').click();
			await expect.poll(() => asked.filter((m) => m.type === 'focus')).toEqual([{ type: 'focus', session_id: SESSIONS[4].id }]);
			tell({ type: 'waiting', sessions: [] });
			tell({ type: 'session', session_id: SESSIONS[4].id, name: 'Home', follows: false });
			await says(page, 'You are talking to Home');
			await say('The backup is finished.', SESSIONS[4].id, '2-1');
			await expect(speech(page)).toContainText('The backup is finished.', { timeout: 15_000 });
			await shot(page, 'home');

			tell({ type: 'session', session_id: WORK.id, name: 'Work', follows: false });
			tell({ type: 'hold', session_id: WORK.id, text: 'is the check green?', ms: 1000 });
			await expect(speech(page)).toContainText('To Work');
			await expect(speech(page)).not.toContainText('is the check green?');
			await expect(subtitles(page)).toContainText('is the check green?');
			await shot(page, 'hold');
			await speech(page).getByRole('button', { name: 'Cancel' }).click();
			await expect.poll(() => asked).toContainEqual({ type: 'cancel' });
			await expect(speech(page)).toHaveCount(0);

			tell({ type: 'ask', text: 'Home what is left to do', sessions: [SESSIONS[4].id, WORK.id] });
			await expect(speech(page)).toContainText('Who is this for?');
			await shot(page, 'ask');
			await speech(page).getByRole('button', { name: 'To Home' }).click();
			await expect.poll(() => asked).toContainEqual({ type: 'answer', session_id: SESSIONS[4].id });
			expect(socks).toHaveLength(1);
			expect(await mics(page)).toBe(1);
		});

		test('a bubble stays where it is dragged, never over the composer or another one', async ({ page }) => {
			await setup(page, {}, [WORK, call(4, 'Home', 1), call(7, 'Nova', 2)]);
			await open(page, 1);
			await expect(named(page, 7)).toBeVisible();
			await still(page);
			await shot(page, 'off');
			const drag = async (i: number, x: number, y: number) => {
				const b = (await named(page, i).boundingBox())!;
				await page.mouse.move(b.x + b.width / 2, b.y + b.height / 2);
				await page.mouse.down();
				await page.mouse.move(x, y, { steps: 8 });
				if (i === 7) await shot(page, 'drag');
				await page.mouse.up();
				await still(page);
			};
			const composer = page.locator('[data-journey="composer"]');
			// Its colour tells whose it is, also under the pointer.
			await named(page, 7).getByRole('button').hover();
			await still(page);
			expect(
				await named(page, 7).getByRole('button').evaluate((el) => getComputedStyle(el).backgroundColor)
			).toBe('rgba(0, 0, 0, 0)');
			const left = name === 'phone' ? 0 : (await page.locator('[data-journey="voice-bubbles"]').boundingBox())!.x;
			await drag(7, use.viewport.width * 0.2, use.viewport.height - 10);
			expect((await named(page, 7).boundingBox())!.x).toBeLessThan(left + 20);
			await apart(named(page, 7), composer);
			await drag(4, 5, use.viewport.height - 40);
			await apart(named(page, 4), named(page, 7));
			await apart(named(page, 4), composer);
			await shot(page, 'dragged');
			const before = await named(page, 4).boundingBox();
			await page.reload();
			await expect(named(page, 4)).toBeVisible();
			await expect(composer).toBeVisible();
			await still(page);
			expect(await named(page, 4).boundingBox()).toEqual(before);
			await expect(bar(page)).toHaveCount(0);
		});

		test('by keyboard the menu is entered and left and a bubble moved; dropped on the X it ends its voice alone, and can be brought back', async ({ page }) => {
			test.setTimeout(90_000);
			if (name === 'phone') await page.setViewportSize({ width: 411, height: 844 });
			const socks = await setup(page, {}, [WORK, call(4, 'Home', 1)]);
			await goVoice(page, 1);
			await test.step('by keyboard', async () => {
				await bubble(page).getByRole('button').focus();
				await page.keyboard.press('Enter');
				await expect(speech(page).getByRole('button', { name: 'Mute microphone' })).toBeFocused();
				await page.keyboard.press('Tab');
				await expect(speech(page).getByRole('button', { name: 'Open session' })).toBeFocused();
				await page.keyboard.press('Escape');
				await expect(speech(page)).toHaveCount(0);
				await expect(page).toHaveURL(new RegExp(at(1)));
				await expect(bubble(page).getByRole('button')).toBeFocused();
				await page.keyboard.press('ArrowLeft');
				await still(page);
				expect((await bubble(page).boundingBox())!.x).toBeLessThan(use.viewport.width / 2);
				const asked: string[] = [];
				socks[0].ws.onMessage((m) => {
					if (typeof m === 'string') asked.push(JSON.parse(m).type);
				});
				socks[0].ws.send(JSON.stringify({ type: 'hold', session_id: WORK.id, text: 'is it done?', ms: 1000 }));
				await expect(speech(page)).toContainText('To Work');
				await page.keyboard.press('Escape');
				await expect.poll(() => asked).toContain('cancel');
				await expect(page).toHaveURL(new RegExp(at(1)));
			});
			await test.step('dropped on the X', async () => {
				const bin = page.locator('[data-journey="voice-bubbles"] .bin');
				const hold = async (i: number, dy: number) => {
					const f = (await page.locator('[data-journey="voice-bubbles"]').boundingBox())!;
					const b = (await named(page, i).boundingBox())!;
					await page.mouse.move(b.x + b.width / 2, b.y + b.height / 2);
					await page.mouse.down();
					await page.mouse.move(f.x + f.width / 2 + 20, f.y + f.height - dy, { steps: 8 });
				};
				await expect(bin).toHaveCount(0);
				await hold(4, 250);
				await expect(bin).toBeVisible();
				await expect(bin).not.toHaveClass(/over/);
				await shot(page, 'bin');
				await page.mouse.up();
				await expect(bin).toHaveCount(0);
				await expect(named(page, 4)).toBeVisible();

				await hold(4, 60);
				await expect(bin).toHaveClass(/over/);
				await still(page, '[data-journey="voice-bubbles"] .bin');
				await shot(page, 'bin-over');
				await page.mouse.up();
				await expect(named(page, 4)).toHaveCount(0);
				await says(page, 'Listening');
				// With one session left the connection is made anew.
				await expect.poll(() => socks.at(-1)?.open).toBe(true);
				await expect.poll(() => mics(page)).toBe(1);
				await page.locator('.toaster-host').getByRole('button', { name: 'Undo' }).click();
				await expect(named(page, 4)).toBeVisible();

				await hold(1, 60);
				await page.mouse.up();
				await expect(named(page, 1)).toHaveCount(0);
				await expect.poll(() => mics(page)).toBe(0);
				await expect(page).toHaveURL(new RegExp(at(1)));
				// The newest one may say that the last words were not sent.
				await page.locator('.toaster-host').getByRole('button', { name: 'Undo' }).last().click();
				await expect(named(page, 1)).toBeVisible();
				await says(page, 'Listening', 30_000);
				await expect.poll(() => mics(page)).toBe(1);
			});
		});
	});
}

type Size = { width: number; height: number };
async function expectControlsFree(page: Page, sock: Sock, name: string, hrefs: string[]) {
	for (const href of hrefs) {
		await visit(page, href);
		await expect(page).toHaveURL(new RegExp(`${href}$`));
		if (href === at(4)) await expect(page.locator('[data-journey="composer"]')).toBeVisible();
		await expect(bubble(page)).toBeVisible();
		await still(page);
		const message = `speech failed: ${name}, ${href}`;
		sock.ws.send(JSON.stringify({ type: 'error', message }));
		const toast = page.locator('.toaster-host .toast').filter({ hasText: message });
		await expect(toast).toBeVisible();
		await still(page, `${PLACED}, .toaster-host`);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/layout-${name}-${href === '/sessions' ? 'list' : 'other'}.png`.replaceAll(' ', '-') });
		for (const other of await page.locator('[data-journey="composer"], .nav.bar').all()) {
			if (await other.isVisible()) await apart(bubble(page), other);
		}
		for (const b of await bubble(page).getByRole('button').all()) {
			const c = (await b.boundingBox())!;
			expect(
				await b.evaluate(
					(el, [x, y]) => el.contains(document.elementFromPoint(x, y)),
					[c.x + c.width / 2, c.y + c.height / 2]
				)
			).toBe(true);
		}
		// The next size starts without it.
		await toast.click();
		await expect(toast).toHaveCount(0);
	}
}

const docked = { enabled: true, side: 'right' };
/** Settings are read once, so each of them is a page load; a size is not. */
const LAYOUTS: [string, Record<string, unknown>, [string, Size, string[]][]][] = [
	[
		'phones and drawer',
		{},
		[
			['phone list', { width: 390, height: 844 }, ['/sessions', at(4)]],
			['phone with the keyboard open', { width: 390, height: 460 }, [at(4)]],
			['small phone', { width: 360, height: 640 }, ['/sessions', at(4)]],
			['drawer', { width: 1280, height: 844 }, [at(4)]]
		]
	],
	['navigation on top', { nav: 'top' }, [['navigation on top', { width: 1280, height: 844 }, ['/sessions', at(4)]]]],
	['conversation docked right', { conversationDock: docked }, [['conversation docked right', { width: 1440, height: 900 }, [at(4), '/settings']]]],
	['new session docked right', { spawnDock: docked }, [['new session docked right', { width: 1440, height: 900 }, ['/sessions', at(4)]]]]
];
for (const [title, settings, sizes] of LAYOUTS) {
	test(`the bubble covers no control: ${title}`, async ({ page }) => {
		const socks = await setup(page, { ...settings, toastPosition: 'bottom-right' });
		await page.setViewportSize(sizes[0][1]);
		await goVoice(page, 1);
		for (const [name, viewport, hrefs] of sizes)
			await test.step(name, async () => {
				await resize(page, viewport);
				await expectControlsFree(page, socks[0], name, hrefs);
			});
	});
}

test.describe('touch', () => {
	test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
	test('a finger held on a bubble opens its menu, and lifting it leaves the menu open', async ({ page }) => {
		const socks = await setup(page, {}, [WORK, call(4, 'Home', 1)]);
		await goVoice(page, 1);
		const asked: string[] = [];
		socks[0].ws.onMessage((m) => {
			if (typeof m === 'string') asked.push(JSON.parse(m).type);
		});
		const cdp = await page.context().newCDPSession(page);
		for (const i of [4, 1]) {
			const b = (await named(page, i).boundingBox())!;
			const touchPoints = [{ x: b.x + b.width / 2, y: b.y + b.height / 2 }];
			await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints });
			await expect(speech(page), 'opens while the finger is held').toHaveAttribute('aria-label', i === 4 ? 'Home' : 'Work');
			const button = named(page, i).getByRole('button').first();
			// Phones differ in when a click follows: here it comes late.
			await button.evaluate((el) => {
				const early = (e: Event) => e.isTrusted && e.stopImmediatePropagation();
				window.addEventListener('click', early, { capture: true });
				el.addEventListener('late', () => {
					window.removeEventListener('click', early, { capture: true });
					el.dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
				}, { once: true });
			});
			await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
			await page.waitForTimeout(400);
			await button.evaluate((el) => el.dispatchEvent(new Event('late')));
			await page.waitForTimeout(200);
			await expect(speech(page).getByRole('button', { name: 'Open session' })).toBeVisible();
			await expect(speech(page)).toHaveAttribute('aria-label', i === 4 ? 'Home' : 'Work');
		}
		expect(asked).not.toContain('focus');
	});
});

test('a bubble shows what its voice does, how loud, and whose it is', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const list = SESSIONS as { bucket?: string; account_name?: string | null }[];
	const before = [4, 7].map((i) => ({ ...list[i] }));
	Object.assign(list[4], { bucket: 'working' });
	Object.assign(list[7], { bucket: 'blocked' });
	try {
		const socks = await setup(page, {}, [WORK, call(4, 'Home', 1), call(7, 'Nova', 2)]);
		await goVoice(page, 1);
		const bead = (i: number) => named(page, i).locator('[data-tsu="VoiceBead"]');
		const picture = (i: number) => bead(i).locator('canvas').evaluate((c) => (c as HTMLCanvasElement).toDataURL());
		const words = (i: number) => bead(i).locator('.words');
		const states = async (...want: string[]) => {
			for (const [n, i] of [1, 4, 7].entries()) await expect(bead(i)).toHaveAttribute('data-state', want[n]);
		};
		await states('listening', 'working', 'needs-you');
		await still(page);
		for (const i of [1, 4, 7]) {
			const [button, glass] = [(await named(page, i).getByRole('button').boundingBox())!, (await bead(i).locator('canvas').boundingBox())!];
			expect(Math.min(button.width, button.height)).toBeGreaterThanOrEqual(44);
			expect(Math.abs(button.x + button.width / 2 - glass.x - glass.width / 2)).toBeLessThanOrEqual(0.5);
			expect(Math.abs(button.y + button.height / 2 - glass.y - glass.height / 2)).toBeLessThanOrEqual(0.5);
		}
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/listening.png` });

		await expect
			.poll(async () => { const was = await picture(1); await page.waitForTimeout(400); return was === (await picture(1)); }, { timeout: 15_000 })
			.toBe(true);

		await visit(page, at(9));
		await expect(page).toHaveURL(new RegExp(SESSIONS[9].id));
		socks.at(-1)!.ws.send(JSON.stringify({ type: 'waiting', sessions: [SESSIONS[4].id] }));
		await states('listening', 'waiting', 'needs-you');
		const text = 'Two things are left. '.repeat(4);
		socks.at(-1)!.ws.send(JSON.stringify({ type: 'speak_start', line_id: '1-1', text, session_id: WORK.id }));
		socks.at(-1)!.ws.send(REPLY);
		socks.at(-1)!.ws.send(JSON.stringify({ type: 'speak_end', line_id: '1-1' }));
		await states('speaking', 'waiting', 'needs-you');
		const was = await picture(1);
		await expect.poll(() => picture(1)).not.toBe(was);
		if (SHOTS) {
			await page.screenshot({ path: `${SHOTS}/speaking.png` });
			await page.setViewportSize({ width: 1280, height: 844 });
			await page.waitForTimeout(500);
			await page.screenshot({ path: `${SHOTS}/speaking-desktop.png` });
			await page.setViewportSize({ width: 390, height: 844 });
		}

		await menu(page, 'Mute');
		await expect(bead(1)).toHaveAttribute('data-state', 'muted', { timeout: 15_000 });
		await named(page, 7).getByRole('button').hover();
		await expect(words(7)).toHaveText('Nova');
		await expect(words(7)).toHaveClass(/shown/);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/named.png` });
		await page.mouse.move(100, 200);
		await expect(words(7)).not.toHaveClass(/shown/);
	} finally {
		for (const [n, i] of [4, 7].entries()) {
			delete list[i].bucket;
			Object.assign(list[i], before[n]);
		}
	}
});

test('a renewed session keeps its bubble where it was, also after a reload', async ({ page }) => {
	const socks = await setup(page, {}, [WORK, call(4, 'Home', 1)]);
	let stored = { voice: { sessions: [WORK, call(4, 'Home', 1)] } };
	await page.route('**/api/v1/settings', (route) => {
		const sent = route.request().postDataJSON();
		if (sent) stored = sent.data ?? sent;
		return route.fulfill({ json: { data: stored } });
	});
	await page.setViewportSize({ width: 1280, height: 844 });
	await goVoice(page, 1);
	await bubble(page).getByRole('button').focus();
	await page.keyboard.press('ArrowLeft');
	await still(page);
	const before = (await named(page, 1).boundingBox())!;
	const { ws } = socks[0];
	ws.send(JSON.stringify({ type: 'superseded', from: WORK.id, to: SESSIONS[10].id }));
	ws.send(JSON.stringify({ type: 'session', session_id: SESSIONS[10].id, name: 'Work 2', follows: true }));
	await expect(named(page, 10)).toHaveClass(/current/);
	await still(page);
	const renewed = (await named(page, 10).boundingBox())!;
	expect(renewed.x).toBe(before.x);
	// The row of the call leaves the composer of the old session, and the page has more room.
	expect(Math.abs(renewed.y - before.y)).toBeLessThan(20);
	await expect.poll(() => stored.voice.sessions.map((s) => s.id)).toContain(SESSIONS[10].id);
	await page.reload();
	await expect(named(page, 10)).toBeVisible();
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	await still(page);
	const after = (await named(page, 10).boundingBox())!;
	// Smaller while nobody talks with it, on the same line.
	expect(after.x + after.width / 2).toBe(before.x + before.width / 2);
	expect(Math.abs(after.y - before.y)).toBeLessThan(20);
});

test('five bubbles have room on a phone on its side; a tap on one answers who it is for, the question off the composer', async ({ page }) => {
	const five = [WORK, call(4, 'Home', 1), call(7, 'Nova', 2), call(10, 'Mango', 3), call(13, 'Falcon', 4)];
	const socks = await setup(page, {}, five);
	const wide = { width: 844, height: 390 };
	await page.setViewportSize(wide);
	await page.goto('/sessions');
	for (const viewport of [wide, { width: 640, height: 360 }])
		await test.step(`room at ${viewport.width}px`, async () => {
			await resize(page, viewport);
			await expect(named(page, 13)).toBeVisible();
			await still(page);
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/side-${viewport.width}.png` });
			const all = [1, 4, 7, 10, 13].map((i) => named(page, i));
			for (const [n, a] of all.entries()) for (const b of all.slice(n + 1)) await apart(a, b);
		});

	await visit(page, at(1));
	await waitForDrawerOpen(page);
	await still(page);
	await startVoice(page);
	const asked: { type: string; session_id?: string }[] = [];
	socks[0].ws.onMessage((m) => {
		if (typeof m === 'string') asked.push(JSON.parse(m));
	});
	const sessions = [1, 4, 7, 10].map((i) => SESSIONS[i].id);
	const text = `Nova is the build green? ${'It was red when I last looked at it this morning. '.repeat(8)}`;
	socks[0].ws.send(JSON.stringify({ type: 'ask', text, sessions }));
	await expect(speech(page)).toContainText('Who is this for?');
	await still(page, `${PLACED}, [data-journey="voice-bubbles"] .speech`);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/low-ask.png` });
	await apart(speech(page), page.locator('[data-journey="composer"]'));
	await named(page, 7).getByRole('button').click();
	await expect.poll(() => asked.filter((m) => m.type !== 'ping').at(-1)).toEqual({ type: 'answer', session_id: SESSIONS[7].id });
	await expect(speech(page)).toHaveCount(0);
});

test('nothing in the conversation but its own controls ends voice; the bubble keeps off a button of the page', async ({ page }) => {
	test.setTimeout(60_000);
	const socks = await setup(page);
	await page.setViewportSize({ width: 1280, height: 844 });
	await goVoice(page, 1);
	const conversation = page.locator('[data-journey="conversation"]');
	for (const label of ['Copy as Markdown', 'Quote reply', 'Read aloud', 'Save as image']) {
		const action = conversation.getByRole('button', { name: label }).last();
		await action.scrollIntoViewIfNeeded();
		await action.click({ force: true });
		await says(page, 'Listening');
	}
	await conversation.getByRole('button', { name: 'More actions' }).click();
	await page.keyboard.press('Escape');
	await page.mouse.click(60, 500);
	await expect(page.locator('[data-journey="composer"]')).toHaveCount(0);
	await says(page, 'Listening');
	expect(socks).toHaveLength(1);
	expect(socks[0].open).toBe(true);

	await test.step('a bubble over a button of the page is moved out of its way', async () => {
		await resize(page, { width: 1280, height: 800 });
		await visit(page, '/context');
		await page.getByRole('button', { name: 'New entry' }).first().click();
		await page.getByRole('textbox').last().fill('a');
		const save = page.locator('[data-journey="save-bar"]');
		await expect(save).toBeVisible();
		await still(page, `${PLACED}, [data-journey="save-bar"]`);
		await apart(bubble(page), save);
	});
});

test.describe('a bubble goes with the voice of its session', () => {
	test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
	const bubbles = (page: Page) => page.locator('[data-journey="voice-bubbles"] [data-session]');
	type Row = Record<string, unknown> & { id: string };
	/** A server that keeps settings, and a list one can take a session from. */
	async function server(page: Page, calls = [WORK]) {
		const socks = await setup(page, {}, calls);
		const it = { socks, stored: { voice: { sessions: calls } }, revision: 1, unlisted: '', answers: [] as Row[] };
		await page.route('**/api/v1/settings', (r) => {
			const sent = r.request().postDataJSON();
			if (sent) [it.stored, it.revision] = [sent.data, it.revision + 1];
			return r.fulfill({ json: { data: it.stored, revision: String(it.revision) } });
		});
		const rows = () => SESSIONS.filter((s) => s.id !== it.unlisted);
		await page.route(/\/api\/v1\/sessions(\?|$)/, (r) => r.fulfill({ json: { sessions: rows(), total: 30 } }));
		await page.route(`**/api/v1/sessions/${WORK.id}`, (r) =>
			r.fulfill({ json: (it.answers.length > 1 ? it.answers.shift() : it.answers[0]) ?? SESSIONS[1] })
		);
		await page.route('**/archive?force=true', (r) => {
			it.unlisted = WORK.id;
			it.answers = [archived];
			return r.fulfill({ json: {} });
		});
		return it;
	}
	const open1 = { ...SESSIONS[1] } as Row;
	const archived = { ...open1, status: 'archived' };
	const refetch = (page: Page) =>
		page.evaluate(() => ['offline', 'online'].forEach((e) => dispatchEvent(new Event(e))));
	const kept = (it: { stored: { voice: { sessions: { id: string }[] } } }) => it.stored.voice.sessions.map((s) => s.id);
	const shot = async (page: Page, id: string) => {
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/off-${id}.png` });
	};

	test('switched off in the conversation: gone at once and after a reload; on again, under its old name', async ({ page }) => {
		const it = await server(page);
		await goVoice(page, 1);
		await expect(bubbles(page)).toHaveCount(1);
		await page.getByRole('button', { name: 'Leave voice mode' }).click();
		await page.waitForTimeout(700);
		await shot(page, 'switched');
		await expect(bubbles(page)).toHaveCount(0, { timeout: 1000 });
		await expect.poll(() => kept(it)).toEqual([]);
		await page.reload();
		await expect(page.locator('[data-journey="composer"]')).toBeVisible();
		await expect(bubbles(page)).toHaveCount(0);
		await startVoice(page);
		await expect(bubbles(page)).toHaveCount(1);
		await expect.poll(() => it.stored.voice.sessions).toMatchObject([{ id: WORK.id, name: 'Work' }]);
	});

	for (const talking of [true, false]) {
		test(`archived on this page, voice ${talking ? 'on' : 'off'}: gone at once`, async ({ page }) => {
			const it = await server(page);
			if (talking) await goVoice(page, 1);
			else await open(page, 1);
			await expect(bubbles(page)).toHaveCount(1);
			await page.getByRole('button', { name: 'Archive', exact: true }).first().click();
			await page.waitForTimeout(700);
			await shot(page, `archived-${talking}`);
			await expect(bubbles(page)).toHaveCount(0, { timeout: 1000 });
			await expect.poll(() => kept(it)).toEqual([]);
			await expect.poll(() => mics(page)).toBe(0);
		});
	}

	test('archived elsewhere, the list ahead of the server: gone, and no voice is started for it', async ({ page }) => {
		const it = await server(page);
		await open(page, 4);
		await expect(bubbles(page)).toHaveCount(1);
		it.answers = [open1, archived];
		it.unlisted = WORK.id;
		await refetch(page);
		await expect(bubbles(page)).toHaveCount(0, { timeout: 20_000 });
		await expect.poll(() => kept(it), { timeout: 12_000 }).toEqual([]);
		expect(it.socks).toHaveLength(0);
	});

	test('archived elsewhere while one talks, and voice switched off before it ends by itself', async ({ page }) => {
		const it = await server(page);
		await goVoice(page, 1);
		it.answers = [archived];
		it.unlisted = WORK.id;
		const asked = page.waitForResponse(`**/api/v1/sessions/${WORK.id}`);
		await refetch(page);
		await asked;
		await page.getByRole('button', { name: 'Leave voice mode' }).click();
		await expect(bubbles(page)).toHaveCount(0, { timeout: 8000 });
		await expect.poll(() => kept(it)).toEqual([]);
	});

	test('followed by a new session: its bubble goes on with that one', async ({ page }) => {
		const it = await server(page);
		await page.route(`**/api/v1/sessions/${SESSIONS[7].id}`, (r) => r.fulfill({ json: SESSIONS[7] }));
		await open(page, 4);
		it.answers = [archived, { ...archived, next_session_id: SESSIONS[7].id }];
		it.unlisted = WORK.id;
		await refetch(page);
		await expect(named(page, 7)).toBeVisible({ timeout: 25_000 });
		await expect(bubbles(page)).toHaveCount(1);
		await expect.poll(() => it.stored.voice.sessions).toMatchObject([{ id: SESSIONS[7].id, name: 'Work' }]);
	});

	test('ended on another device: gone here without a reload', async ({ page }) => {
		const it = await server(page);
		await open(page, 4);
		await expect(bubbles(page)).toHaveCount(1);
		[it.stored, it.revision] = [{ voice: { sessions: [] } }, 9];
		await expect(bubbles(page)).toHaveCount(0, { timeout: 14_000 });
	});
});

test('dictating in another session is not heard by the live one', async ({ page }) => {
	const socks = await setup(page, {}, [WORK], true);
	await page.route('**/api/v1/voice/transcribe', (r) => r.fulfill({ json: { text: 'dictated words' } }));
	await page.setViewportSize({ width: 1280, height: 844 });
	await goVoice(page, 1);
	await visit(page, at(4));
	await waitForDrawerOpen(page);
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('radio', { name: 'Mic' }).click();
	await expect(page.locator('[data-journey="voice-recording"]')).toBeVisible();
	await says(page, 'Paused');
	const before = socks[0].audio;
	// The fake microphone beeps every second, loud enough for the detector.
	await page.waitForTimeout(4000);
	expect(socks[0].audio).toBe(before);
	await page.locator('[data-journey="voice-controls"] > button').first().click();
	await expect(page.locator('[data-journey="composer"] textarea')).toHaveValue(/dictated words/);
	await says(page, 'Listening');
});

test('the bubble follows a rename, and voice ends with its session', async ({ page }) => {
	const socks = await setup(page);
	await page.clock.install();
	/** The list is asked for again every so often: the page's clock goes on by a second a time. */
	const passUntil = (done: () => Promise<boolean>) =>
		expect
			.poll(
				async () => {
					await page.clock.fastForward(1000);
					return done();
				},
				{ timeout: 30_000, intervals: [50] }
			)
			.toBe(true);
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
	const name = () => bubble(page).getByRole('button').getAttribute('aria-label');
	await passUntil(async () => !!(await name())?.includes('a better name'));
	gone = true;
	await visit(page, '/settings');
	await visit(page, '/sessions');
	await passUntil(async () => (await page.locator('[data-journey="voice-bubbles"]').count()) === 0);
	await expect(page.locator('.toaster-host .toast')).toContainText('a better name');
	await expect.poll(() => mics(page)).toBe(0);
	expect(socks).toHaveLength(1);
});

const SHEET = 'dialog[data-tsu="Modal"][open]';
const pressable = (b: Locator) =>
	b.evaluate((el) => {
		const r = el.getBoundingClientRect();
		return el.contains(document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2));
	});

test('voice is muted from a native shell, a sheet that covers it and the notifications; ended, it leaves no button behind', async ({ page }) => {
	test.setTimeout(90_000);
	await setup(page);
	await page.setViewportSize({ width: 390, height: 844 });
	await goVoice(page, 1);
	const command = (name: string) =>
		page.evaluate(
			(c) => dispatchEvent(new CustomEvent('cctui:live-voice-command', { detail: { command: c } })),
			name
		);
	const last = () => page.evaluate(() => (globalThis as Spied).states.at(-1));
	await test.step('a native shell can mute, and is told', async () => {
		await command('mute');
		await expect.poll(last).toMatchObject({ active: true, muted: true });
		await command('mute');
		await expect(bar(page)).toContainText('Muted');
		await command('unmute');
		await expect.poll(last).toMatchObject({ active: true, muted: false });
	});
	await visit(page, '/sessions');
	await expect(bubble(page)).toBeVisible();
	const sheet = page.locator(SHEET);
	for (const [name, viewport] of [
		['phone', { width: 390, height: 844 }],
		['small phone with the keyboard open', { width: 360, height: 420 }],
		['desktop', { width: 1280, height: 844 }]
	] as const)
		await test.step(name, async () => {
			await resize(page, viewport);
			await page.getByRole('button', { name: 'New session' }).first().click();
			const mute = sheet.getByRole('button', { name: 'Mute microphone' });
			await expect(mute).toBeVisible();
			await still(page, 'dialog[open]');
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
		});
	await test.step('the notifications panel can mute too, a native shell can stop', async () => {
		await resize(page, { width: 390, height: 844 });
		await page.getByRole('button', { name: 'Notifications' }).first().click();
		const panel = page.locator('dialog[open]');
		const mute = panel.getByRole('button', { name: 'Mute microphone' });
		await expect(mute).toBeVisible();
		await still(page, 'dialog[open]');
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/sheet-notifications.png` });
		expect(await pressable(mute)).toBe(true);
		for (const other of await panel.locator('.nc-head button').all()) {
			if ((await other.getAttribute('aria-label')) !== 'Mute microphone') await apart(mute, other);
		}
		await mute.click();
		await expect.poll(() => mics(page)).toBe(0);
		await command('stop');
		await expect.poll(last).toMatchObject({ active: false, sessionId: null });
		await expect(page.locator('[data-journey="voice-modal-mute"]')).toHaveCount(0);
	});
	await test.step('without voice a sheet has no button for it', async () => {
		await page.keyboard.press('Escape');
		await expect(page.locator('dialog[open]')).toHaveCount(0);
		await page.getByRole('button', { name: 'New session' }).first().click();
		await expect(sheet).toBeVisible();
		await expect(page.locator('[data-journey="voice-modal-mute"]')).toHaveCount(0);
		await page.keyboard.press('Escape');
		await expect(sheet).toHaveCount(0);
		await visit(page, at(1));
		await waitForDrawerOpen(page);
		await expect(bar(page)).toHaveCount(0);
	});
});

test('muted means no microphone: while voice starts, and through a change of mode', async ({ page }) => {
	await setup(page);
	await page.setViewportSize({ width: 390, height: 844 });
	await open(page, 1);
	const mode = async (name: string) => {
		await page.getByRole('button', { name: 'Voice modes' }).click();
		await page.getByRole('radio', { name }).click();
	};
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
	const socks = await setup(page);
	await page.clock.install();
	const step = (seconds: number) => page.clock.fastForward(seconds * 1000);
	let network = true;
	let pings = 0;
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		const sock: Sock = { session: '', ws, open: true, audio: 0 };
		socks.push(sock);
		ws.onMessage((m) => {
			if (typeof m === 'string' && m.includes('"ping"')) pings++;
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
	/** Long enough without a word for the app to ask whether anyone is there. */
	const quiet = async () => {
		const asked = pings;
		await step(5);
		await expect.poll(() => pings, { message: 'asks for a sign of life' }).toBeGreaterThan(asked);
	};
	// A second question proves that the answer to the first one counted.
	await quiet();
	await quiet();
	expect(socks).toHaveLength(1);
	network = false;
	await quiet();
	await step(10);
	await says(page, 'Reconnecting');
	network = true;
	// Gives up the attempt that nobody answered.
	await step(10);
	await says(page, 'Listening', 15_000);
	await menu(page, 'Mute microphone');
	const before = socks.length;
	network = false;
	await page.waitForTimeout(500);
	await page.evaluate(() => dispatchEvent(new Event('online')));
	await step(8);
	await says(page, 'Reconnecting');
	network = true;
	await step(10);
	await says(page, 'Muted', 15_000);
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
	await open(page, 1);
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('radio', { name: 'Voice' }).click();
	await expect.poll(() => connections, { timeout: 30_000 }).toBe(2);
	await expect.poll(() => read.at(-1)).toBe(reply[2]);
	expect(read).toEqual(reply);
});

test('a reply is marked while it is read, keeps playing in the bubble, and a lost connection comes back; another session takes voice over', async ({ page }) => {
	test.setTimeout(90_000);
	await page.setViewportSize({ width: 390, height: 844 });
	const socks = await setup(page);
	const now = Date.now();
	const reply = (text: string, seq: number) => ({ type: 'text', content: text, ts: now + seq, seq });
	await page.route(`**/api/v1/sessions/${WORK.id}/conversation*`, (route) =>
		route.fulfill({ json: [reply('The **tests** pass.', 1), reply('The build is green too.', 2)] })
	);
	await goVoice(page, 1);
	const { ws } = socks[0];
	const say = (line_id: string, text: string) => {
		ws.send(JSON.stringify({ type: 'speak_start', line_id, text }));
		ws.send(REPLY);
		ws.send(JSON.stringify({ type: 'speak_end', line_id }));
	};
	const line = (text: string) => page.locator('[data-journey="line"]').filter({ hasText: text });
	const mark = page.getByTestId('line-reading');
	await expect(mark).toHaveCount(0);
	say('1-1', 'The tests pass.');
	say('1-2', 'The build is green too.');
	await expect(line('The tests pass').getByTestId('line-reading')).toBeVisible({ timeout: 15_000 });
	await expect(mark, 'the second one has only arrived').toHaveCount(1);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/reading.png` });
	await expect(line('The build is green').getByTestId('line-reading')).toBeVisible({ timeout: 30_000 });
	await expect(mark).toHaveCount(1);
	await expect(mark).toHaveCount(0, { timeout: 30_000 });

	await test.step('elsewhere the bubble goes on speaking, and a lost connection comes back', async () => {
		await visit(page, '/settings');
		const tell = (msg: object) => ws.send(JSON.stringify(msg));
		tell({ type: 'state', state: 'speaking' });
		tell({ type: 'speak_start', line_id: '2-1', text: 'reply' });
		ws.send(REPLY);
		tell({ type: 'speak_end', line_id: '2-1' });
		tell({ type: 'state', state: 'listening' });
		await says(page, 'Speaking', 15_000);
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/phone-speaking.png` });
		await visit(page, '/accounts');
		await says(page, 'Speaking');
		await says(page, 'Listening', 15_000);

		await socks[0].ws.close();
		await says(page, 'Reconnecting');
		if (SHOTS) await page.screenshot({ path: `${SHOTS}/phone-reconnecting.png` });
		await says(page, 'Listening');
		expect(socks.map((s) => s.session)).toEqual([SESSIONS[1].id, SESSIONS[1].id]);
		expect(await mics(page)).toBe(1);
		const states = await page.evaluate(() => (globalThis as Spied).states);
		expect(states.slice(states.findIndex((s) => s.active)).every((s) => s.active)).toBe(true);
		expect(states.map((s) => s.status)).toContain('reconnecting');
	});
	await test.step('started in a session that has no name yet it goes there: one microphone', async () => {
		await resize(page, { width: 1280, height: 844 });
		await visit(page, at(4));
		await waitForDrawerOpen(page);
		await page.getByRole('button', { name: 'Voice modes' }).click();
		await page.getByRole('radio', { name: 'Voice' }).click();
		await nameForVoice(page, 'Home');
		await says(page, 'You are talking to Home', 30_000);
		await expect.poll(() => mics(page)).toBe(1);
		// The first one stays a moment, for what was just said there to be delivered.
		await expect
			.poll(() => socks.filter((s) => s.open).map((s) => s.session), { timeout: 25_000 })
			.toEqual([SESSIONS[4].id]);
	});
});
