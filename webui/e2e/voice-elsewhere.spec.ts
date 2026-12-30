// A call that runs on another device: seen on every page, and ended from there.
import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { SESSIONS, stubDrawer, waitForDrawerOpen } from './drawer.fixture';

const SHOTS = process.env.VOICE_SHOTS_DIR;

test.use({
	permissions: ['microphone'],
	launchOptions: {
		args: [
			'--use-fake-device-for-media-stream',
			'--use-fake-ui-for-media-stream',
			'--autoplay-policy=no-user-gesture-required',
			'--js-flags=--liftoff-only'
		]
	}
});
test.skip(({ browserName }) => browserName !== 'chromium', 'fake media devices are Chromium flags');

type Call = { conversation: string; device: string | null; session_id: string; since: number; own: boolean };
type Spied = typeof globalThis & { mics: MediaStreamTrack[] };

const at = (i: number) => `/sessions/${SESSIONS[i].id}`;
const since = () => new Date().setHours(0, 5, 0, 0);
const MAC: Call = { conversation: 'mac', device: 'Firefox · macOS', session_id: SESSIONS[1].id, since: since(), own: true };

/** What the server knows, by the rule of the real one: the own calls, and those
 *  of others with the session asked for. */
async function setup(page: Page, calls: Call[]) {
	await page.addInitScript(() => {
		const g = globalThis as Spied;
		g.mics = [];
		const open = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
		navigator.mediaDevices.getUserMedia = async (c) => {
			const stream = await open(c);
			for (const track of stream.getAudioTracks()) track.enabled = false;
			g.mics.push(...stream.getAudioTracks());
			return stream;
		};
	});
	await stubDrawer(page, { turns: 6 });
	await page.route('**/api/v1/voice/config', (r) =>
		r.fulfill({ json: { enabled: true, stt: true, tts: true, stt_model: 's', stt_language: null, tts_model: 't', tts_voice: 'v', tts_format: 'mp3' } })
	);
	const data = { voice: { sessions: [{ id: SESSIONS[1].id, name: 'Work', color: 0 }] } };
	await page.route('**/api/v1/settings', (r) => r.fulfill({ json: { data } }));
	await page.route('**/api/v1/voice/calls*', (r) => {
		const session = new URL(r.request().url()).searchParams.get('session');
		return r.fulfill({ json: { calls: calls.filter((c) => c.own || c.session_id === session) } });
	});
	const ended: unknown[] = [];
	await page.route('**/api/v1/voice/calls/end', (r) => {
		const body = r.request().postDataJSON();
		ended.push(body);
		calls.splice(calls.findIndex((c) => c.conversation === body.conversation), 1);
		return r.fulfill({ status: 204 });
	});
	const socks: WebSocketRoute[] = [];
	await page.routeWebSocket(/\/ws\/voice/, (ws) => {
		socks.push(ws);
	});
	return { ended, socks };
}

const lines = (page: Page) => page.locator('[data-journey="voice-elsewhere"] .call');
const visit = (page: Page, href: string) =>
	page.evaluate((to) => {
		const a = document.createElement('a');
		a.href = to;
		document.body.append(a);
		a.click();
		a.remove();
	}, href);

for (const { name, use } of [
	{ name: 'phone', use: { viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true } },
	{ name: 'desktop', use: { viewport: { width: 1280, height: 844 } } }
]) {
	test.describe(name, () => {
		test.use(use);
		const shot = async (page: Page, id: string) => {
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}-${id}.png` });
		};

		test('the own call shows on every page, on one row, and one button ends it', async ({ page }) => {
			const { ended } = await setup(page, [{ ...MAC }]);
			await page.goto('/sessions');
			for (const [id, href] of [['list', '/sessions'], ['settings', '/settings'], ['conversation', at(4)]]) {
				await visit(page, href);
				if (id === 'conversation') await waitForDrawerOpen(page);
				await expect(lines(page)).toHaveCount(1);
				await expect(lines(page)).toContainText('In a call on Firefox · macOS since 00:05');
				await expect(lines(page)).toBeInViewport({ ratio: 1 });
				const cut = await lines(page).locator('.line').evaluate((el) => el.scrollWidth > el.clientWidth);
				expect(cut, 'the whole line can be read').toBe(false);
				expect((await lines(page).boundingBox())!.height).toBeLessThanOrEqual(48);
				const button = (await lines(page).getByRole('button').boundingBox())!;
				expect(button.height).toBeGreaterThanOrEqual(43.9);
				await shot(page, `elsewhere-${id}`);
			}
			const [line, composer] = [
				(await lines(page).boundingBox())!,
				(await page.locator('[data-journey="composer"]').boundingBox())!
			];
			expect(line.y + line.height).toBeLessThanOrEqual(composer.y);
			await page.getByRole('button', { name: 'End the call on Firefox · macOS' }).click();
			await expect(lines(page)).toHaveCount(0);
			await shot(page, 'none');
			expect(ended).toEqual([{ conversation: 'mac', device: expect.stringContaining('Chrome') }]);
		});

		test('the call of another user shows only in the conversation it is held with', async ({ page }) => {
			await setup(page, [{ ...MAC, own: false }]);
			await page.goto(at(1));
			await expect(lines(page)).toContainText('Firefox · macOS');
			await visit(page, at(4));
			await expect(lines(page)).toHaveCount(0);
			await visit(page, '/settings');
			await expect(lines(page)).toHaveCount(0);
		});

		test('two devices of one name are two lines', async ({ page }) => {
			const { ended } = await setup(page, [{ ...MAC }, { ...MAC, conversation: 'other', own: false }]);
			await page.goto(at(1));
			await expect(lines(page)).toHaveCount(2);
			await shot(page, 'two');
			await lines(page).nth(1).getByRole('button').click();
			await expect(lines(page)).toHaveCount(1);
			expect(ended).toMatchObject([{ conversation: 'other' }]);
		});
	});
}

test('a call ended from elsewhere turns the microphone off, says so, and a reload starts nothing', async ({ page }) => {
	const calls: Call[] = [];
	const { socks } = await setup(page, calls);
	const live = () => page.evaluate(() => (globalThis as Spied).mics.filter((t) => t.readyState === 'live').length);
	await page.goto(at(1));
	await page.getByRole('button', { name: 'Voice modes' }).click();
	await page.getByRole('radio', { name: 'Voice' }).click();
	await expect.poll(live, { timeout: 30_000 }).toBe(1);
	socks[0].send(JSON.stringify({ type: 'resumed', utterances: 0, ticket: '1' }));
	socks[0].send(JSON.stringify({ type: 'moved', device: 'Chrome · Android', ended: true }));
	await expect.poll(live).toBe(0);
	await expect(page.getByText('Call ended from Chrome · Android')).toBeVisible();
	await expect(page.locator('[data-journey="voice-live"]')).toHaveCount(0);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/desktop-ended.png` });
	calls.push({ ...MAC });
	await page.evaluate(() => window.dispatchEvent(new Event('visibilitychange')));
	await expect(lines(page)).toHaveCount(1);
	/** The bottom of the toast's visible box. */
	const foot = () =>
		page.getByText('Call ended from Chrome · Android').evaluate((el) => {
			let box: Element | null = el;
			while (box && getComputedStyle(box).borderBottomWidth === '0px') box = box.parentElement;
			return box!.getBoundingClientRect().bottom;
		});
	await expect
		.poll(async () => (await foot()) <= (await lines(page).boundingBox())!.y, 'the toast stands above the line')
		.toBe(true);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/desktop-both.png` });
	await page.reload();
	await expect(page.locator('[data-journey="composer"]')).toBeVisible();
	await page.waitForTimeout(1500);
	expect(await live()).toBe(0);
	expect(socks).toHaveLength(1);
});
