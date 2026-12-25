import { expect, test, type BrowserContext, type Page, type WebSocketRoute } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { SESSIONS, stubDrawer } from './drawer.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;
const clip = (name: string) => readFileSync(new URL(`./fixtures/voice/${name}.mp3`, import.meta.url));
const REPLY = clip('reply');
const USER = clip('user');

test.use({
	permissions: ['microphone'],
	viewport: { width: 390, height: 844 },
	hasTouch: true,
	isMobile: true,
	video: SHOTS ? { mode: 'on', size: { width: 390, height: 844 } } : 'off',
	launchOptions: { args: ['--autoplay-policy=no-user-gesture-required', '--js-flags=--liftoff-only'] }
});
test.skip(({ browserName }) => browserName !== 'chromium', 'one browser is enough for page-level audio');

type Frame = { type: string } & Record<string, unknown>;
type Named = { id: string; name: string; voice?: string };
type Spied = typeof globalThis & { say: (b64: string) => Promise<void>; mics: number };

const call = (i: number, name: string, color: number, voice?: string) => ({
	id: SESSIONS[i].id,
	name,
	color,
	...(voice && { voice })
});
const WORK = call(1, 'Work', 0);
const HOME = call(4, 'Home', 1, 'juno');
const NOVA = call(7, 'Nova', 2, 'ryan');

/** A quiet room: the microphone hears a faint hiss, and `say`. */
function room() {
	const g = globalThis as Spied;
	const ctx = new AudioContext();
	const air = ctx.createGain();
	const hiss = ctx.createBufferSource();
	hiss.buffer = ctx.createBuffer(1, ctx.sampleRate, ctx.sampleRate);
	hiss.buffer.getChannelData(0).forEach((_, i, a) => (a[i] = (Math.random() - 0.5) * 0.002));
	hiss.loop = true;
	hiss.connect(air);
	hiss.start();
	g.mics = 0;
	navigator.mediaDevices.getUserMedia = async () => {
		g.mics++;
		await ctx.resume();
		const mic = ctx.createMediaStreamDestination();
		air.connect(mic);
		return mic.stream;
	};
	g.say = async (b64) => {
		const src = ctx.createBufferSource();
		src.buffer = await ctx.decodeAudioData(Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)).buffer);
		src.connect(air);
		src.start();
	};
}

/** Live voice with `sessions`, and a server that says what it is asked to. */
async function talk(page: Page, sessions: Named[], devices: ((device: unknown) => void)[] = []) {
	await page.addInitScript(room);
	await stubDrawer(page, { turns: 3 });
	await page.route('**/api/v1/voice/config', (r) =>
		r.fulfill({
			json: {
				enabled: true,
				stt: true,
				tts: true,
				stt_model: 'parakeet',
				stt_language: null,
				tts_model: 'phonon-en',
				tts_voice: 'harper',
				tts_format: 'mp3'
			}
		})
	);
	await page.route('**/api/v1/voice/voices', (r) => r.fulfill({ json: { voices: ['harper', 'juno', 'ryan'] } }));
	const puts: { id: string; voice: string | null; speed: number | null }[] = [];
	const open = SESSIONS.map((s) => ({ ...s, voice_override: undefined as unknown }));
	await page.route(/\/api\/v1\/sessions(\?.*)?$/, (r) => r.fulfill({ json: { sessions: open, total: open.length } }));
	await page.route('**/api/v1/sessions/*/voice', (r) => {
		const id = new URL(r.request().url()).pathname.split('/').at(-2) ?? '';
		const over = r.request().postDataJSON();
		puts.push({ id, ...over });
		const mine = open.find((s) => s.id === id);
		if (mine) mine.voice_override = over;
		return r.fulfill({ json: mine });
	});
	let saved: { voice: { sessions: Named[] } } & Record<string, unknown> = { voice: { sessions } };
	await page.route('**/api/v1/settings', (r) => {
		if (r.request().method() === 'PUT') saved = r.request().postDataJSON().data;
		return r.fulfill({ json: { data: saved } });
	});
	const sent: Frame[] = [];
	let sockets = 0;
	let gen = 0;
	let server: WebSocketRoute | undefined;
	const tell = (msg: object) => server?.send(JSON.stringify(msg));
	const line = (session_id: string, text: string, more: object = {}) => {
		const line_id = `1-${++gen}`;
		tell({ type: 'speak_start', line_id, session_id, text, ...more });
		server?.send(REPLY);
		tell({ type: 'speak_end', line_id });
	};
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		server = ws;
		sockets++;
		let part = false;
		let ended = 0;
		const over = () => tell({ type: 'delivered', utterances: ++ended, sent: false });
		ws.onMessage((m) => {
			if (typeof m !== 'string') {
				if (!part) over();
				part = false;
				return;
			}
			const msg: Frame = JSON.parse(m);
			sent.push(msg);
			part = msg.type === 'part';
			if (msg.type === 'utterance_end') over();
			if (msg.type === 'resume' && !msg.silent) {
				if (!msg.ticket) for (const leave of devices.splice(0)) leave(msg.device);
				devices.push((device) => ws.send(JSON.stringify({ type: 'moved', device })));
				ws.send(JSON.stringify({ type: 'resumed', utterances: 0, ticket: '1' }));
			}
			if (msg.type !== 'speak_up') return;
			const id = msg.session_id as string;
			[`${sessions.find((s) => s.id === id)?.name} here.`, ...(msg.lines as string[])].forEach((text, up) =>
				line(id, text, { up })
			);
		});
		tell({ type: 'state', state: 'listening' });
	});
	await page.goto(`/sessions/${WORK.id}`);
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('radio', { name: 'Voice' }).click();
	await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening', { timeout: 30_000 });
	return {
		tell,
		line,
		puts,
		sockets: () => sockets,
		saved: () => saved.voice.sessions,
		asked: (type: string) => sent.filter((f) => f.type === type),
		mics: () => page.evaluate(() => (globalThis as Spied).mics)
	};
}

const bubble = (page: Page, s: Named) => page.locator(`[data-journey="voice-bubbles"] [data-session="${s.id}"]`);
const speech = (page: Page) => page.locator('[data-journey="voice-bubbles"] .speech:not([data-tsu])');
const shot = async (page: Page, id: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${id}.png` });
};

for (const sessions of [[WORK], [WORK, HOME, NOVA]]) {
	test(`voice and name change from the bubble while talking, ${sessions.length} in the call`, async ({ page }) => {
		test.setTimeout(60_000);
		const s = await talk(page, sessions);
		const several = sessions.length > 1;
		const name = speech(page).getByRole('textbox', { name: 'What you call it' });
		const rename = () => speech(page).getByRole('button', { name: 'What you call it' }).click();
		await bubble(page, WORK).getByRole('button').click();
		if (several)
			await test.step('a name typed and left by Escape is not kept', async () => {
				await rename();
				await name.fill('Garden');
				await page.keyboard.press('Escape');
				await expect(speech(page)).toHaveCount(0);
				await expect(bubble(page, WORK).getByRole('button')).toHaveAccessibleName(/^Work: /);
				await bubble(page, WORK).getByRole('button').click();
			});
		await rename();
		await expect(name).toHaveValue('Work');
		await shot(page, `edit-${sessions.length}`);
		if (several) {
			await name.fill('Home');
			await expect(speech(page)).toContainText('Another voice session has this name.');
			await shot(page, 'edit-taken');
			await name.press('Enter');
			expect(s.saved()[0].name).toBe('Work');
		}
		await name.fill('Office');
		await name.press('Enter');
		await expect.poll(() => s.saved()[0].name).toBe('Office');
		await speech(page).getByRole('combobox', { name: 'Voice' }).selectOption('ryan');
		await expect.poll(() => s.puts).toEqual([{ id: WORK.id, voice: 'ryan', speed: null }]);
		await speech(page).getByRole('combobox', { name: 'Speed' }).selectOption('2');
		await expect.poll(() => s.puts.at(-1)).toEqual({ id: WORK.id, voice: 'ryan', speed: 2 });
		if (several) {
			await expect
				.poll(() => s.asked('roster').at(-1)?.sessions)
				.toEqual([
					{ id: WORK.id, name: 'Office', voice: 'ryan' },
					{ id: HOME.id, name: 'Home', voice: 'juno' },
					{ id: NOVA.id, name: 'Nova', voice: 'ryan' }
				]);
		} else await expect.poll(() => s.asked('mode').at(-1)?.voice).toBe('ryan');
		await shot(page, `edited-${sessions.length}`);
		await page.keyboard.press('Escape');
		await expect(speech(page)).toHaveCount(0);
		await expect(bubble(page, WORK).getByRole('button')).toHaveAccessibleName(/^Office: .*Listening/);
		if (several)
			await test.step('left by a tap beside the menu it is kept', async () => {
				await bubble(page, WORK).getByRole('button').click();
				await rename();
				await name.fill('Garden');
				await page.mouse.click(8, 120);
				await expect(speech(page)).toHaveCount(0);
				await expect.poll(() => s.saved()[0].name).toBe('Garden');
			});
		s.line(WORK.id, 'Now in the other voice.');
		await expect(bubble(page, WORK)).toHaveClass(/speaking/);
		expect([s.sockets(), await s.mics()]).toEqual([1, 1]);
	});
}

test('another session speaks up in a silence, stops for the user and goes on later', async ({ page }) => {
	test.setTimeout(90_000);
	const s = await talk(page, [WORK, HOME, NOVA]);
	const queue = (session_id: string, text: string, urgent = false) =>
		s.tell({ type: 'queued', id: text, session_id, text, urgent, replaces: false });
	s.line(WORK.id, 'A long reply is being read.');
	await expect(bubble(page, WORK)).toHaveClass(/speaking/);
	queue(NOVA.id, 'The nightly run is green.');
	queue(HOME.id, 'The backup stopped. May I delete the old copies?', true);
	await expect(bubble(page, HOME).getByRole('button')).toHaveAccessibleName(/Home has something to say/);
	await expect(bubble(page, HOME).locator('[data-tsu="VoiceBead"]')).toHaveAttribute('data-state', 'waiting');
	await shot(page, 'queued');
	expect(s.asked('speak_up')).toEqual([]);

	await expect(bubble(page, HOME)).toHaveClass(/speaking/, { timeout: 20_000 });
	await expect(bubble(page, WORK)).toHaveClass(/current/);
	await expect(speech(page)).toContainText('Home here.');
	await shot(page, 'speaks-up');
	expect(s.asked('speak_up')).toEqual([
		{ type: 'speak_up', session_id: HOME.id, lines: ['The backup stopped.', 'May I delete the old copies?'] }
	]);
	await expect(speech(page)).toContainText('The backup stopped.', { timeout: 10_000 });

	await page.evaluate((b64) => (globalThis as Spied).say(b64), USER.toString('base64'));
	await expect.poll(() => s.asked('hush').length, { timeout: 10_000 }).toBe(1);
	await expect(bubble(page, HOME)).not.toHaveClass(/speaking/);
	await expect(bubble(page, HOME).locator('[data-tsu="VoiceBead"]')).toHaveAttribute('data-state', 'waiting');
	await shot(page, 'stopped');

	await expect.poll(() => s.asked('speak_up').length, { timeout: 30_000 }).toBe(2);
	expect(s.asked('speak_up')[1]).toMatchObject({ session_id: HOME.id });
	expect((s.asked('speak_up')[1].lines as string[]).at(-1)).toBe('May I delete the old copies?');

	await bubble(page, WORK).getByRole('button').click();
	const others = speech(page).getByRole('switch', { name: 'Let others speak up' });
	await expect(others).toBeChecked();
	await others.click();
	await expect(others).not.toBeChecked();
	await expect(bubble(page, HOME)).not.toHaveClass(/speaking/);
	await shot(page, 'switch');
	await speech(page).getByRole('button', { name: 'End voice' }).click();
	await expect(page.getByText('Not heard: Home, Nova. It is in the conversation.')).toBeVisible();
	await shot(page, 'not-heard');
});

test('voice started on one device leaves the other, and a tap brings it back', async ({ page, browser }) => {
	const devices: ((device: unknown) => void)[] = [];
	const here = await talk(page, [WORK], devices);
	here.line(WORK.id, 'A long reply is being read.');
	await expect(bubble(page, WORK)).toHaveClass(/speaking/);
	const context: BrowserContext = await browser.newContext({
		permissions: ['microphone'],
		viewport: { width: 1280, height: 844 },
		...(SHOTS && { recordVideo: { dir: `${SHOTS}/other-device`, size: { width: 1280, height: 844 } } })
	});
	const other = await context.newPage();
	await talk(other, [WORK], devices);
	await expect(page.getByText(/^Voice is on your other device: Chrome/)).toBeVisible();
	await expect(bubble(page, WORK)).not.toHaveClass(/speaking/);
	await expect(page.locator('[data-journey="voice-live"]')).toHaveCount(0);
	expect(here.asked('unheard')).toHaveLength(1);
	await shot(page, 'moved');
	await page.waitForTimeout(3000);
	expect(here.sockets(), 'it does not come back by itself').toBe(1);

	await page.getByRole('button', { name: 'Take it back' }).click();
	await expect(page.locator('[data-journey="voice-live"]')).toContainText('Listening', { timeout: 30_000 });
	await expect(page.getByText(/^Voice is on your other device/)).toHaveCount(0);
	await expect(other.getByText(/^Voice is on your other device: Chrome/)).toBeVisible();
	await context.close();
});
