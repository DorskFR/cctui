import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { readFileSync, writeFileSync } from 'node:fs';
import { stubDrawer, nameForVoice, waitForDrawerOpen } from './drawer.fixture';

const OUT = process.env.VOICE_ECHO_DIR;
const clip = (name: string) => readFileSync(new URL(`./fixtures/voice/${name}.mp3`, import.meta.url));
const REPLY = clip('reply');
const USER = clip('user');
const REPLY_S = 4.5;
const USER_S = 3.2;

test.use({ permissions: ['microphone'], launchOptions: { args: ['--autoplay-policy=no-user-gesture-required', '--js-flags=--liftoff-only'] } });
test.skip(({ browserName }) => browserName !== 'chromium', 'one browser is enough for page-level audio');

type Room = typeof globalThis & { say: (b64: string, gain: number, seconds?: number) => Promise<void>; echoing: number; toned: number; at: number; saidAt: number; now: () => number };

/** A microphone in the same room as the speaker, with no echo cancellation:
 *  it hears whatever the page plays, `echo` times as loud, and `say`. */
function room(echo: number) {
	const g = globalThis as Room;
	const ctx = new AudioContext();
	const air = ctx.createGain();
	const hiss = ctx.createBufferSource();
	hiss.buffer = ctx.createBuffer(1, ctx.sampleRate * 2, ctx.sampleRate);
	hiss.buffer.getChannelData(0).forEach((_, i, a) => (a[i] = (Math.random() - 0.5) * 0.004));
	hiss.loop = true;
	hiss.connect(air);
	hiss.start();
	navigator.mediaDevices.getUserMedia = async () => {
		await ctx.resume();
		const mic = ctx.createMediaStreamDestination();
		air.connect(mic);
		return mic.stream;
	};
	const source = (buffer: AudioBuffer, gain: number, delay: number) => {
		const src = ctx.createBufferSource();
		const level = ctx.createGain();
		const lag = ctx.createDelay(1);
		src.buffer = buffer;
		level.gain.value = gain;
		lag.delayTime.value = delay;
		src.connect(level).connect(lag).connect(air);
		return src;
	};
	g.say = async (b64, gain, seconds) => {
		const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
		const src = source(await ctx.decodeAudioData(bytes.buffer), gain, 0);
		g.saidAt = ctx.currentTime;
		src.start(0, 0, seconds);
	};
	g.now = () => ctx.currentTime - g.saidAt;
	g.echoing = 0;
	g.toned = 0;
	const start = AudioBufferSourceNode.prototype.start;
	AudioBufferSourceNode.prototype.start = function (this: AudioBufferSourceNode, ...args: Parameters<typeof start>) {
		start.apply(this, args);
		if (this.context === ctx || !this.buffer) return;
		g.toned++;
		g.at = g.now();
		source(this.buffer, echo, 0.05).start();
	};
	const blobs = new Map<string, Blob>();
	const url = URL.createObjectURL.bind(URL);
	URL.createObjectURL = (o) => {
		const made = url(o);
		if (o instanceof Blob) blobs.set(made, o);
		return made;
	};
	const play = HTMLMediaElement.prototype.play;
	HTMLMediaElement.prototype.play = async function (this: HTMLMediaElement) {
		await play.call(this);
		const blob = blobs.get(this.src);
		if (!blob) return;
		const src = source(await ctx.decodeAudioData(await blob.arrayBuffer()), echo, 0.15);
		src.playbackRate.value = this.playbackRate;
		const stop = () => src.stop();
		this.addEventListener('pause', stop, { once: true });
		src.start(0, this.currentTime);
		g.echoing++;
	};
}

/** Which seconds of `clip` are in `pcm` as recorded: the room only delays and
 *  scales them, so a stretch of the waveform matches itself and nothing else. */
const scores: string[] = [];
async function heardIn(page: Page, pcm: Buffer, clip: Buffer) {
	page.on('console', (m) => m.text().startsWith('SCORE') && scores.push(m.text().slice(6)));
	return page.evaluate(
		async ([a, b]) => {
			const RATE = 4000;
			const bytes = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0)).buffer;
			const raw = new Int16Array(bytes(a));
			const heard = Float32Array.from({ length: Math.floor(raw.length / 4) }, (_, i) => {
				let sum = 0;
				for (let k = 0; k < 4; k++) sum += raw[i * 4 + k] / 32768;
				return sum / 4;
			});
			const audio = await new OfflineAudioContext(1, 1, RATE).decodeAudioData(bytes(b));
			const said = audio.getChannelData(0);
			const found: number[] = [];
			const n = RATE / 2;
			for (let at = 0; at + n <= said.length; at += n) {
				const part = said.subarray(at, at + n);
				const energy = part.reduce((e, v) => e + v * v, 0);
				if (energy / n < 1e-4) continue;
				let best = 0, where = 0;
				for (let lag = 0; lag + n <= heard.length; lag++) {
					let dot = 0;
					let power = 1e-9;
					for (let i = 0; i < n; i += 2) {
						dot += part[i] * heard[lag + i];
						power += heard[lag + i] * heard[lag + i];
					}
					const score = (2 * dot * dot) / (energy * power);
					if (score > best) [best, where] = [score, lag];
				}
				if (best > 0.36) found.push(at / RATE);
				console.log('SCORE ' + at / RATE + ':' + best.toFixed(2) + '@' + (where / RATE).toFixed(2));
			}
			return found;
		},
		[pcm.toString('base64'), clip.toString('base64')] as const
	);
}

async function talk(page: Page, mode: 'voice' | 'whisper', echo: number, bargeIn = true) {
	await page.addInitScript(room, echo);
	await stubDrawer(page, { turns: 3 });
	await page.route('**/api/v1/settings', (r) =>
		r.fulfill({ json: { data: { voice: { mode, bargeIn, replyDelayMs: 0, endOfTurnMs: 1500 } } } })
	);
	await page.route('**/api/v1/voice/config', (r) =>
		r.fulfill({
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
	const sent: Buffer[] = [];
	const said: string[] = [];
	let ended = 0;
	let part = false;
	let server: WebSocketRoute | undefined;
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		server = ws;
		ws.onMessage((m) => {
			if (typeof m === 'string') {
				said.push(JSON.parse(m).type);
				part = said.at(-1) === 'part';
				if (said.at(-1) === 'utterance_end') ended++;
			} else {
				sent.push(Buffer.from(m));
				// Audio that is not announced as a part ends its utterance.
				if (!part) ended++;
				part = false;
			}
		});
	});
	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	await page.locator('[data-journey="voice-controls"] > button').first().click();
	await nameForVoice(page, 'Work');
	const bar = page.locator('[data-journey="voice-live"]');
	await expect(bar).toContainText('Listening', { timeout: 30_000 });
	await page.waitForTimeout(1000);
	let line = 0;
	return {
		said,
		bar,
		tell: (msg: object) => server?.send(JSON.stringify(msg)),
		heard: (clip: Buffer) => heardIn(page, Buffer.concat(sent), clip),
		/** What `say` said has been sent to its end. */
		sentWhole: (n = 1) => expect.poll(() => ended, { timeout: 15_000 }).toBeGreaterThanOrEqual(n),
		seconds: () => sent.reduce((n, b) => n + b.length, 0) / 32_000,
		reply: async () => {
			const id = `1-${++line}`;
			const tell = (msg: object) => server?.send(JSON.stringify(msg));
			tell({ type: 'state', state: 'speaking' });
			tell({ type: 'speak_start', line_id: id, text: 'reply' });
			server?.send(REPLY);
			tell({ type: 'speak_end', line_id: id });
			tell({ type: 'state', state: 'listening' });
			await expect.poll(() => page.evaluate(() => (globalThis as Room).echoing)).toBe(line);
		},
		say: (gain = 1, seconds = USER_S) =>
			page.evaluate(([b, g, s]) => (globalThis as Room).say(b, g, s), [USER.toString('base64'), gain, seconds] as const),
		save: (name: string) => {
			if (!OUT) return;
			const pcm = Buffer.concat(sent);
			const head = Buffer.alloc(44);
			head.write('RIFF', 0);
			head.writeUInt32LE(36 + pcm.length, 4);
			head.write('WAVEfmt ', 8);
			for (const [at, v] of [[16, 16], [24, 16_000], [28, 32_000], [40, pcm.length]]) head.writeUInt32LE(v, at);
			for (const [at, v] of [[20, 1], [22, 1], [32, 2], [34, 16]]) head.writeUInt16LE(v, at);
			head.write('data', 36);
			writeFileSync(`${OUT}/${name}.wav`, Buffer.concat([head, pcm]));
		}
	};
}

for (const mode of ['voice', 'whisper'] as const) {
	test.describe(mode, () => {
		test('a reply heard by the microphone is neither sent nor cut', async ({ page }) => {
			const t = await talk(page, mode, 0.6);
			await t.reply();
			await expect(t.bar).toContainText('Speaking');
			await page.waitForTimeout((REPLY_S + 3) * 1000);
			t.save(`${mode}-alone`);
			expect(t.said).not.toContain('interrupt');
			expect(t.seconds()).toBe(0);
		});

		test('an answer right after a reply is sent without the reply', async ({ page }) => {
			const t = await talk(page, mode, 0.6);
			await t.reply();
			await expect(t.bar).toContainText('Listening', { timeout: 15_000 });
			await page.waitForTimeout(700);
			await t.say();
			await t.sentWhole();
			t.save(`${mode}-after`);
			expect(await t.heard(REPLY)).toEqual([]);
			expect((await t.heard(USER)).length).toBeGreaterThanOrEqual(5);
			expect(t.said).not.toContain('interrupt');
		});

		test('the sounds for sent and not sent are not taken for speech', async ({ page }) => {
			const t = await talk(page, mode, 1);
			const before = t.said.length;
			for (let n = 1; n <= 4; n++) {
				t.tell({ type: 'delivered', utterances: n, sent: n % 2 === 1 });
				await expect.poll(() => page.evaluate(() => (globalThis as Room).toned)).toBe(n);
				await page.waitForTimeout(2200);
			}
			expect(t.said.slice(before).filter((m) => m !== 'ping')).toEqual([]);
			expect(t.seconds()).toBe(0);
			await t.say();
			await page.waitForTimeout(USER_S * 1000 - 200);
			t.tell({ type: 'delivered', utterances: 5, sent: true });
			await t.sentWhole();
			scores.length = 0;
			const heard = await t.heard(USER);
			await expect.poll(() => scores.length).toBeGreaterThanOrEqual(5);
			const tone = await page.evaluate(() => (globalThis as Room).at.toFixed(2));
			console.log('MEASURE', heard.length, 'tone', tone, 'sent', t.seconds().toFixed(2), scores.join(' '), t.said.filter((m) => m !== 'ping').join(','));
			if (heard.length < 5) t.save(`failed-${test.info().repeatEachIndex}`);
			expect(heard.length).toBeGreaterThanOrEqual(5);
		});

		test('a soft, short answer after a loud sentence is sent', async ({ page }) => {
			const t = await talk(page, mode, 1);
			await t.say();
			await t.sentWhole();
			const loud = t.seconds();
			t.tell({ type: 'delivered', utterances: 1, sent: true });
			await expect.poll(() => page.evaluate(() => (globalThis as Room).toned)).toBe(1);
			await t.say(0.15, 0.7);
			await t.sentWhole(2);
			t.save(`${mode}-soft-after-loud`);
			expect(t.seconds() - loud).toBeGreaterThan(0.6);
		});

		for (const gain of [1, 0.15]) {
			test(`a short answer over the sound is sent, at level ${gain}`, async ({ page }) => {
				const t = await talk(page, mode, 1);
				t.tell({ type: 'delivered', utterances: 1, sent: true });
				await expect.poll(() => page.evaluate(() => (globalThis as Room).toned)).toBe(1);
				await t.say(gain, 0.7);
				await t.sentWhole();
				t.save(`${mode}-short-${gain}`);
				expect(t.seconds()).toBeGreaterThan(0.6);
				expect((await t.heard(USER)).length).toBeGreaterThanOrEqual(1);
			});
		}
	});
}

test('talking over a reply still interrupts it, without sending what it had said', async ({ page }) => {
	const t = await talk(page, 'voice', 0.08);
	await t.reply();
	await page.waitForTimeout(2500);
	await t.say();
	await expect.poll(() => t.said, { timeout: 3000 }).toContain('interrupt');
	await t.sentWhole();
	t.save('barge');
	expect((await t.heard(REPLY)).every((s) => s >= 2)).toBe(true);
	expect((await t.heard(USER)).length).toBeGreaterThanOrEqual(4);
});
