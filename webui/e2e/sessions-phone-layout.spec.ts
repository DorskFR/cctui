import { expect, test, type Locator, type Page } from '@playwright/test';
import { SESSIONS, stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { resize } from './tiles.fixture';

const SHOTS = process.env.LAYOUT_SHOTS_DIR;
const s = SESSIONS[1] as { id: string };
const ACTIONS = ['Look at the five trip cards before 7 January', 'Update the app once by hand on the other phone (to 0.46.0)'].map(
	(title, n) => ({ id: `a${n}`, title, detail: 'In the app.', kind: 'action', blocking: false, status: 'open', created_at: new Date().toISOString() })
);

test.use({ hasTouch: true, isMobile: true, colorScheme: 'dark' });
test.skip(({ browserName }) => browserName !== 'chromium', 'touch emulation is a Chromium feature');

async function open(page: Page) {
	await page.setViewportSize({ width: 360, height: 780 });
	await stubDrawer(page);
	const named = { ...s, name: 'overlord 4', account_name: 'main', room_id: 'room-1', room_name: 'overlord', machine_name: 'dev1', working_dir: '/home/user/Documents', adapter_id: 'claude-code', context_tokens: 90_000, context_window: 200_000 };
	await page.route(`**/api/v1/sessions/${s.id}`, (r) => r.fulfill({ json: named }));
	await page.route(/\/api\/v1\/sessions(\?|$)/, (r) =>
		r.fulfill({ json: { sessions: SESSIONS.map((x) => ((x as { id: string }).id === s.id ? named : x)), total: SESSIONS.length } })
	);
	await page.route(/\/api\/v1\/accounts(\?|$)/, (r) => r.fulfill({ json: [{ id: 'acc-1', name: 'main', emoji: '🎃', provider: 'anthropic', providers: [] }] }));
	await page.route('**/api/v1/voice/config', (r) =>
		r.fulfill({ json: { enabled: true, stt: true, tts: true, stt_model: 'm', stt_language: null, tts_model: 'm', tts_voice: 'v', tts_format: 'mp3' } })
	);
	await page.route('**/user-actions', (r) => r.fulfill({ json: { session_id: s.id, items: ACTIONS } }));
	await page.goto(`/sessions?session=${s.id}`);
	await waitForDrawerOpen(page);
	await page.getByRole('button', { name: /Needs you/ }).click();
}

/** `text` is Android's font size setting, which its WebView applies to text only. */
const enlarge = (page: Page, text: number) =>
	page.evaluate((scale) => {
		const sized = [...document.querySelectorAll<HTMLElement>('body *')].map((el) => [el, parseFloat(getComputedStyle(el).fontSize)] as const);
		for (const [el, px] of sized) el.style.fontSize = `${px * scale}px`;
	}, text);

const middle = async (l: Locator) => {
	const b = (await l.boundingBox())!;
	return b.y + b.height / 2;
};

test('card, header and composer line up', async ({ page }) => {
	await open(page);
	let shown = 1;
	for (const [width, text] of [
		[360, 1],
		[411, 1],
		[411, 1.3],
		[360, 1.3]
	])
		await test.step(`${width}px, text ${text}`, async () => {
			await resize(page, { width, height: 780 });
			if (text !== shown) await enlarge(page, text);
			shown = text;
			await page.waitForTimeout(300);
			await page.locator('[data-ua-row]').last().scrollIntoViewIfNeeded();
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/${width}-${text}.png` });

			for (const row of await page.locator('[data-ua-row]').all()) {
				const box = row.locator('[data-tsu="Checkbox"]');
				const title = row.locator('[data-ua-title]');
				const line = await title.evaluate((el) => {
					const text = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
					while (text.nextNode() && !text.currentNode.textContent?.trim());
					const r = document.createRange();
					r.selectNodeContents(text.currentNode);
					const first = r.getClientRects()[0];
					return first.top + first.height / 2;
				});
				expect.soft(Math.abs((await middle(box)) - line), 'checkbox beside its title').toBeLessThanOrEqual(4);
			}

			await expect(page.locator('[data-testid="provider-pill-context"]')).toBeVisible();
			const name = page.locator('[data-journey="rename"]');
			await expect.soft(page.getByText('🎃').first()).toBeVisible();
			const cut = await name.locator('[data-tsu="Text"], span').first().evaluate((el) => el.scrollWidth - el.clientWidth);
			// The narrowest phone with large text shortens it by a few letters.
			expect.soft(cut, 'the name is readable').toBeLessThanOrEqual(width === 360 && text > 1 ? 20 : 1);
			await expect.soft(page.locator('[data-journey="head-meta"]')).not.toContainText('◎');

			const field = page.locator('[data-journey="message"]');
			const off = await field.evaluate((el) => {
				const cs = getComputedStyle(el);
				const b = el.getBoundingClientRect();
				const text = b.top + parseFloat(cs.borderTopWidth) + parseFloat(cs.paddingTop) + parseFloat(cs.lineHeight) / 2;
				const g = el.closest('[data-tsu="InputGroup"]')!.getBoundingClientRect();
				return { text: text - (g.top + g.height / 2), field: b.height, group: g.height, line: cs.lineHeight, font: cs.fontSize };
			});
			expect.soft(Math.abs(off.text), 'the placeholder is centred').toBeLessThanOrEqual(2);
			expect.soft(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBeLessThanOrEqual(0);
		});
});

test('a row preview is on its line or out of sight, never cut to its top pixels', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 780 });
	const folders = ['a', 'widgets', 'acme-release-tools', 'acme-release-tools-and-more', 'a-folder-name-that-fills-the-whole-row'];
	const rows = folders.map((folder, n) => ({
		...SESSIONS[n],
		name: `row ${n}`,
		bucket: 'done',
		working_dir: `/home/alice/${folder}`,
		last_message_text: 'The checks are green and the release is out'
	}));
	await stubDrawer(page);
	await page.route(/\/api\/v1\/sessions(\?|$)/, (r) => r.fulfill({ json: { sessions: rows, total: rows.length } }));
	await page.goto('/sessions');
	await expect(page.locator('[data-journey="session"]')).toHaveCount(rows.length);
	const cut = await page.locator('.l2').evaluateAll((lines) =>
		lines.flatMap((line) => {
			const text = line.querySelector('.preview');
			if (!text) return [];
			const [a, b] = [line.getBoundingClientRect(), text.getBoundingClientRect()];
			const onTheLine = b.top < a.top + a.height / 2;
			return onTheLine || b.top >= a.bottom ? [] : [`${text.textContent}: ${b.top - a.top} of ${a.height}`];
		})
	);
	expect(cut).toEqual([]);
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/rows.png` });
});
