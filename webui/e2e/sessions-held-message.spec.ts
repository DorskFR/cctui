import { expect, test } from '@playwright/test';
import { resize, session, stubApi } from './tiles.fixture';

const SHOTS = process.env.HELD_SHOTS;
const TARGET = { ...session(4), name: 'release coordinator' };
const HELD = {
	kind: 'held_message',
	ref_id: '7f0c1f0e-0000-4000-8000-000000000001',
	session_id: TARGET.id,
	session_label: TARGET.name,
	title: 'Message held, cache expired: release coordinator',
	detail:
		'lane b (claude-code on box): Heads-up: please don’t push to those branches today.\n\nIdle for 65 min; delivering writes ~331k tokens (~$2.07) again.',
	cut: false,
	blocking: false,
	created_at: '2026-12-24T09:00:00Z'
};

const SIZES = [
	['desktop', { width: 1280, height: 800 }],
	['phone', { width: 390, height: 844 }]
] as const;

test('a held message is decided on its session with the keyboard', async ({ page }) => {
	await page.setViewportSize(SIZES[0][1]);
	await stubApi(page, [TARGET]);
	let items: object[] = [HELD];
	const acts: unknown[] = [];
	await page.route('**/api/v1/waiting', (r) => r.fulfill({ json: { items } }));
	await page.route('**/api/v1/notifications/*/act', (r) => {
		acts.push(r.request().postDataJSON());
		items = [];
		return r.fulfill({ json: { notification: {}, applied: true } });
	});
	// The waiting list loads once the live socket is open.
	await page.routeWebSocket(/\/api\/v1\/ws(\?|$)/, () => {});
	await page.goto(`/sessions/${TARGET.id}`);
	const card = page.getByTestId('held-message');
	await expect(card).toContainText('don’t push to those branches', { timeout: 20_000 });
	await expect(card.getByRole('button')).toHaveText(['As follow-up', 'Deliver anyway', 'Drop']);
	for (const [device, viewport] of SIZES)
		await test.step(device, async () => {
			await resize(page, viewport);
			await expect(card.getByRole('button')).toHaveText(['As follow-up', 'Deliver anyway', 'Drop']);
			if (SHOTS) await page.screenshot({ path: `${SHOTS}/${device}-held.png`, animations: 'disabled' });
			const width = await page.evaluate(() => (document.scrollingElement as Element).scrollWidth - innerWidth);
			expect(width).toBeLessThanOrEqual(0);
		});
	await card.getByRole('button', { name: 'As follow-up' }).focus();
	await page.keyboard.press('Enter');
	await expect(card).toHaveCount(0);
	expect(acts).toEqual([{ action: 'followup', note: null, channel: 'web' }]);
});
