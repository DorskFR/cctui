import { expect, test, type Page } from '@playwright/test';
import { SESSIONS, stubDrawer, waitForDrawerOpen } from './drawer.fixture';
import { resize } from './tiles.fixture';

const SHOTS = process.env.NEEDS_YOU_SHOTS_DIR;
const ago = (min: number) => new Date(Date.now() - min * 60_000).toISOString();
const sid = SESSIONS[1].id as string;
const action = (id: string, title: string, detail: string | null, blocking = false) => ({
	id, title, detail, kind: 'decision', blocking, status: 'open', note: null, created_at: ago(1), resolved_at: null, resolved_by: null
});
const OPEN = [
	action('a1', 'Voice redesign: pick how it looks and how you switch', 'Four taps, with pictures.'),
	action('a2', 'Plug in the blue key', null, true)
];

async function open(page: Page, items: object[], over: object = {}) {
	const ticks: string[] = [];
	await stubDrawer(page);
	const sessions = SESSIONS.map((s) => (s.id === sid ? { ...s, attention: 'needs_input', ...over } : s));
	await page.route(/\/api\/v1\/sessions(\?|$)/, (r) =>
		r.fulfill({ json: { sessions, parents: [], next_cursor: null, partial: false } })
	);
	await page.route(`**/api/v1/sessions/${sid}/user-actions`, (r) => r.fulfill({ json: { session_id: sid, items } }));
	await page.route('**/user-actions/*/tick', (r) => {
		ticks.push(new URL(r.request().url()).pathname);
		return r.fulfill({ json: { session_id: sid, items: items.slice(1) } });
	});
	await page.goto(`/sessions?session=${sid}`);
	await waitForDrawerOpen(page);
	return ticks;
}

/** Leaves the end of the transcript, as someone reading back does. */
async function scrollUp(page: Page) {
	// A wheel before the transcript is laid out has nothing to scroll.
	await expect(async () => {
		const box = (await page.locator('[data-journey="activity"]').boundingBox())!;
		await page.mouse.move(box.x + box.width / 2, box.y - 150);
		await page.mouse.wheel(0, -900);
		await expect(page.getByRole('button', { name: 'Jump to bottom' })).toBeVisible({ timeout: 1000 });
	}).toPass({ timeout: 15_000 });
}
const shot = async (page: Page, name: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, animations: 'disabled' });
};

const SIZES = [
	['phone', { width: 390, height: 844 }],
	['desktop', { width: 1440, height: 900 }]
] as const;

for (const [name, size] of SIZES) {
	test.describe(`what waits for the user, on ${name}`, () => {
		test.use({ viewport: size });

		test('opens above the composer wherever the transcript is scrolled, and is answered there', async ({ page }) => {
			const ticks = await open(page, OPEN);
			await scrollUp(page);
			await shot(page, `${name}-scrolled`);
			const toggle = page.getByTestId('needs-you-toggle');
			await expect(toggle).toContainText('2');
			const item = (text: string) => page.getByText(text).filter({ visible: true }).first();
			await expect(item('Plug in the blue key')).not.toBeInViewport();
			await expect(toggle).toContainText('Waiting for you');
			const line = (await page.locator('[data-journey="activity"]').boundingBox())!;
			const word = (await toggle.boundingBox())!;
			expect(word.width, 'only the words are the button').toBeLessThan(200);
			expect(line.x + line.width - word.x - word.width, 'at the right end').toBeLessThan(24);
			expect(word.height, 'as high as its line').toBeGreaterThanOrEqual(22);
			await page.mouse.click(line.x + 40, line.y + line.height / 2);
			await expect(toggle, 'the line itself does nothing').toHaveAttribute('aria-expanded', 'false');
			await toggle.click();
			await expect(page.locator('[data-ua-row]'), 'shown in one place only').toHaveCount(2);
			await expect(page.locator('[data-ua-row]').first()).toBeInViewport();
			await expect(page.locator('[data-ua-row]').last()).toBeInViewport();
			await expect(page.locator('[data-journey="composer"]')).toBeInViewport();
			await shot(page, `${name}-open`);
			await page.getByTestId('needs-you-dock').getByRole('checkbox', { name: 'Plug in the blue key' }).click({ force: true });
			await expect.poll(() => ticks.length).toBe(1);
			await expect(toggle).toHaveAttribute('aria-expanded', 'true');
			await toggle.click();
			await expect(page.getByTestId('needs-you-dock')).toBeHidden();
		});

		test('the card in the transcript shows its whole list when it is opened', async ({ page }) => {
			await open(page, [...OPEN, action('a3', 'Read the plan', null), action('a4', 'Say when', null)]);
			const head = page.getByRole('button', { name: /Needs you/ });
			await expect(head).toHaveAttribute('aria-expanded', 'false');
			await head.click();
			await expect(page.locator('[data-ua-row]').first()).toBeInViewport({ ratio: 1 });
			await expect(page.locator('[data-ua-row]').last()).toBeInViewport({ ratio: 1 });
		});

		test('a half-filled answer survives opening and closing', async ({ page }) => {
			let push = (_: object) => {};
			await page.routeWebSocket(/\/api\/v1\/ws(\?|$)/, (ws) => {
				push = (f) => ws.send(JSON.stringify(f));
				// A real server closes each replay; until then, or for ten seconds, prompts are held back.
				push({ type: 'prompts_synced' });
				ws.onMessage((m) => {
					const { type, session_id } = JSON.parse(String(m));
					if (type === 'subscribe') push({ type: 'prompts_replayed', session_id });
				});
			});
			await open(page, []);
			const q = (question: string, labels: string[]) => ({
				header: question, question, multiSelect: false, options: labels.map((label) => ({ label, description: '' }))
			});
			push({
				type: 'ask_question', session_id: sid, question: 'Which colour?', preamble: null,
				questions: [q('Which colour?', ['Blue', 'Green']), q('Which size?', ['Small', 'Large'])]
			});
			const toggle = page.getByTestId('needs-you-toggle');
			const green = page.getByRole('radio', { name: 'Green' }).or(page.getByRole('button', { name: 'Green' })).first();
			await green.click();
			const picked = async () => (await green.getAttribute('aria-checked')) ?? (await green.getAttribute('aria-pressed')) ?? String(await green.isChecked());
			expect(await picked()).toBe('true');
			await toggle.click();
			await expect(page.getByTestId('needs-you-dock')).toBeVisible();
			await expect.poll(picked, { message: 'filled in the transcript, then opened' }).toBe('true');
			await toggle.click();
			await toggle.click();
			await expect.poll(picked, { message: 'closed and opened again' }).toBe('true');
		});
	});
}

test('says what a session without a listed item asked for', async ({ page }) => {
	const outcome = {
		id: 'o1', session_id: sid, dispatch_id: null, turn_seq: null, status: 'needs_input', headline: 'Which colour should the button have?',
		body: 'Blue or green.', evidence: [], source: 'tool', created_at: ago(2)
	};
	await open(page, [], { latest_outcome: outcome });
	for (const [name, size] of SIZES)
		await test.step(name, async () => {
			await resize(page, size);
			await scrollUp(page);
			await page.getByTestId('needs-you-toggle').click();
			await expect(page.getByTestId('outcome-details')).toContainText('Which colour should the button have?');
			await expect(page.getByTestId('outcome-details')).toBeInViewport();
			await shot(page, `${name}-outcome`);
			await page.getByTestId('needs-you-toggle').click();
			await expect(page.getByTestId('needs-you-dock')).toBeHidden();
		});
});

test('nothing open, nothing to press', async ({ page }) => {
	await open(page, [], { attention: null });
	for (const [name, size] of SIZES)
		await test.step(name, async () => {
			await resize(page, size);
			await expect(page.locator('[data-journey="activity"]')).toBeVisible();
			await expect(page.getByTestId('needs-you-toggle')).toHaveCount(0);
		});
});
