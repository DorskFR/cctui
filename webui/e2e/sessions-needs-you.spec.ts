import { expect, test, type Page } from '@playwright/test';
import { SESSIONS, stubDrawer, waitForDrawerOpen } from './drawer.fixture';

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
	await page.waitForTimeout(500);
	const box = (await page.locator('[data-journey="activity"]').boundingBox())!;
	await page.mouse.move(box.x + box.width / 2, box.y - 150);
	await page.mouse.wheel(0, -900);
	await expect(page.getByRole('button', { name: 'Jump to bottom' })).toBeVisible();
}
const shot = async (page: Page, name: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, animations: 'disabled' });
};

for (const [name, size] of [
	['phone', { width: 390, height: 844 }],
	['desktop', { width: 1440, height: 900 }]
] as const) {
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
			const text = (await page.getByText('Waiting for you').last().boundingBox())!;
			const edge = (await page.locator('[data-journey="activity"]').boundingBox())!;
			expect(text.x - edge.x, 'the text starts at the left').toBeLessThan(40);
			// The whole line is the button, not only its right end.
			const line = (await page.locator('[data-journey="activity"]').boundingBox())!;
			await page.mouse.click(line.x + 40, line.y + line.height / 2);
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

		test('says what a session without a listed item asked for', async ({ page }) => {
			const outcome = {
				id: 'o1', session_id: sid, dispatch_id: null, turn_seq: null, status: 'needs_input', headline: 'Which colour should the button have?',
				body: 'Blue or green.', evidence: [], source: 'tool', created_at: ago(2)
			};
			await open(page, [], { latest_outcome: outcome });
			await scrollUp(page);
			await page.getByTestId('needs-you-toggle').click();
			await expect(page.getByTestId('outcome-details')).toContainText('Which colour should the button have?');
			await expect(page.getByTestId('outcome-details')).toBeInViewport();
			await shot(page, `${name}-outcome`);
		});

		test('nothing open, nothing to press', async ({ page }) => {
			await open(page, [], { attention: null });
			await expect(page.locator('[data-journey="activity"]')).toBeVisible();
			await expect(page.getByTestId('needs-you-toggle')).toHaveCount(0);
		});
	});
}
