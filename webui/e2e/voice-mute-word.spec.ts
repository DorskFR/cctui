import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { readFileSync } from 'node:fs';
import { nameForVoice, stubDrawer, waitForDrawerOpen } from './drawer.fixture';

const clip = (name: string) => readFileSync(new URL(`./fixtures/voice/${name}.mp3`, import.meta.url));
const USER = clip('user');
const LANGUAGES = {
	en: { off: 'muted', on: 'unmuted', texts: ['Muted.', 'Unmuted.'], mute: 'Mute microphone', unmute: 'Unmute microphone', listening: 'Listening', start: 'Start talking' },
	fr: { off: 'micro-coupe', on: 'micro-ouvert', texts: ['Micro coupé.', 'Micro ouvert.'], mute: 'Couper le micro', unmute: 'Réactiver le micro', listening: "À l'écoute", start: 'Commencer à parler' }
} as const;

if (process.env.VOICE_FIREFOX !== '1') {
	test.use({ permissions: ['microphone'], launchOptions: { args: ['--autoplay-policy=no-user-gesture-required', '--js-flags=--liftoff-only'] } });
	test.skip(({ browserName }) => browserName !== 'chromium', 'one browser is enough for page-level audio');
}

type Room = typeof globalThis & { say: (b64: string) => Promise<void>; words: number };

/** A microphone in the same room as the speaker, with no echo cancellation: it
 *  hears the page's words `echo` times as loud, and `say`. */
function room(echo: number) {
	const g = globalThis as Room;
	const ctx = new AudioContext();
	const air = ctx.createGain();
	const noise = ctx.createBuffer(1, ctx.sampleRate * 2, ctx.sampleRate);
	noise.getChannelData(0).forEach((_, i, a) => (a[i] = (Math.random() - 0.5) * 0.004));
	const hiss = ctx.createBufferSource();
	hiss.buffer = noise;
	hiss.loop = true;
	hiss.connect(air);
	hiss.start();
	navigator.mediaDevices.getUserMedia = async () => {
		await ctx.resume();
		const mic = ctx.createMediaStreamDestination();
		air.connect(mic);
		return mic.stream;
	};
	const sound = async (bytes: ArrayBuffer, gain: number, delay: number) => {
		const src = ctx.createBufferSource();
		const level = ctx.createGain();
		src.buffer = await ctx.decodeAudioData(bytes);
		level.gain.value = gain;
		src.connect(level).connect(air);
		return { src, start: () => src.start(ctx.currentTime + delay) };
	};
	g.say = async (b64) => (await sound(Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)).buffer, 1, 0)).start();
	g.words = 0;
	const blobs = new Map<string, Blob>();
	const url = URL.createObjectURL.bind(URL);
	URL.createObjectURL = (o) => {
		const made = url(o);
		if (o instanceof Blob) blobs.set(made, o);
		return made;
	};
	const play = HTMLMediaElement.prototype.play;
	HTMLMediaElement.prototype.play = async function (this: HTMLMediaElement) {
		const blob = blobs.get(this.src);
		await play.call(this);
		if (!blob) return;
		g.words++;
		const heard = await sound(await blob.arrayBuffer(), echo, 0.08);
		heard.src.playbackRate.value = this.playbackRate;
		heard.start();
	};
}

async function talk(page: Page, lang: 'en' | 'fr', { echo = 1, voice = {}, away = false } = {}) {
	const words = LANGUAGES[lang];
	await page.addInitScript(room, echo);
	await page.addInitScript((l) => localStorage.setItem('PARAGLIDE_LOCALE', l), lang);
	await stubDrawer(page, { turns: 3 });
	await page.route('**/api/v1/settings', (r) =>
		r.fulfill({ json: { data: { locale: lang, voice: { mode: 'voice', replyDelayMs: 0, endOfTurnMs: 1500, ...voice } } } })
	);
	await page.route('**/api/v1/voice/config', (r) =>
		r.fulfill({
			json: { enabled: true, stt: true, tts: true, stt_model: 'parakeet', stt_language: null, tts_model: 'kokoro', tts_voice: 'af_heart', tts_format: 'mp3' }
		})
	);
	const asked: string[] = [];
	await page.route('**/api/v1/voice/speak', (r) => {
		const { text } = r.request().postDataJSON();
		asked.push(text);
		if (away) return r.fulfill({ status: 503, json: { error: 'the speech service is away' } });
		return r.fulfill({ contentType: 'audio/mpeg', body: clip(text === words.texts[0] ? words.off : words.on) });
	});
	const sent: string[] = [];
	let seconds = 0;
	let server: WebSocketRoute | undefined;
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		server = ws;
		ws.onMessage((m) => {
			if (typeof m !== 'string') {
				sent.push('audio');
				seconds += m.length / 32_000;
				return;
			}
			const { type, commands } = JSON.parse(m);
			if (type === 'mode' && commands) ws.send(JSON.stringify({ type: 'commands' }));
			if (type !== 'ping') sent.push(type);
		});
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	await page.locator('[data-journey="voice-controls"] > button').first().click();
	await nameForVoice(page, 'Work', words.start);
	const bar = page.locator('[data-journey="voice-live"]');
	await expect(bar).toContainText(words.listening, { timeout: 30_000 });
	await page.waitForTimeout(1200);
	sent.length = 0;
	const composer = page.locator('[data-journey="composer"]');
	return {
		asked,
		sent,
		seconds: () => seconds,
		tell: (msg: object) => server?.send(JSON.stringify(msg)),
		mute: () => composer.getByRole('button', { name: words.mute }).click(),
		unmute: () => composer.getByRole('button', { name: words.unmute }).click(),
		said: () => page.evaluate(() => (globalThis as Room).words),
		say: () => page.evaluate((b) => (globalThis as Room).say(b), USER.toString('base64'))
	};
}

for (const lang of ['en', 'fr'] as const) {
	test(`${lang}: the page says it is muted and unmuted, and never hears itself say so`, async ({ page }) => {
		test.setTimeout(90_000);
		const t = await talk(page, lang);
		expect(t.asked.toSorted(), 'made at the start of the call, once').toEqual([...LANGUAGES[lang].texts].toSorted());
		for (let n = 1; n <= 2; n++) {
			await t.mute();
			await expect.poll(t.said).toBe(2 * n - 1);
			await page.waitForTimeout(1500);
			await t.unmute();
			await expect.poll(t.said).toBe(2 * n);
			await page.waitForTimeout(3500);
		}
		// By voice the microphone stays open: it hears "Muted" as well.
		t.tell({ type: 'command', command: 'mute' });
		await expect.poll(t.said).toBe(5);
		await page.waitForTimeout(2500);
		t.tell({ type: 'command', command: 'unmute' });
		await expect.poll(t.said).toBe(6);
		await page.waitForTimeout(3500);
		expect(t.sent, 'neither a command nor a message').toEqual([]);
		expect(t.asked).toHaveLength(2);
		await t.say();
		await expect.poll(() => t.sent.at(-1), { timeout: 15_000 }).toBe('audio');
	});
}

test('who talks right after unmuting is sent from the first word on', async ({ page }) => {
	const t = await talk(page, 'en', { echo: 0.05 });
	await t.mute();
	await page.waitForTimeout(1500);
	await t.unmute();
	await t.say();
	await expect.poll(() => t.sent.filter((s) => s === 'audio').length, { timeout: 15_000 }).toBeGreaterThanOrEqual(1);
	await page.waitForTimeout(2500);
	expect(t.seconds(), 'of 3.2 s and the pause after it').toBeGreaterThan(4.2);
});

test('without the speech service it only sounds, and that is not taken for speech either', async ({ page }) => {
	const t = await talk(page, 'en', { away: true });
	await t.mute();
	await page.waitForTimeout(800);
	expect(await t.said()).toBe(0);
	await t.unmute();
	await page.waitForTimeout(3000);
	expect(t.sent).toEqual([]);
});
