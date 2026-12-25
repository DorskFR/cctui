import { expect, test } from '@playwright/test';
import { SESSIONS, stubDrawer } from './drawer.fixture';

const parent = { ...SESSIONS[0], pinned: true, name: 'coordinator' };
const kids = (count: number, status: string) =>
	Array.from({ length: count }, (_, i) => i + 1).map((n) => ({
		...SESSIONS[n],
		name: `helper ${n}`,
		parent_id: parent.id,
		status,
		metadata: { ...(SESSIONS[n].metadata as object), subagent: true }
	}));
const rest = SESSIONS.slice(7);

for (const [name, size] of [
	['phone', { width: 390, height: 844 }],
	['desktop', { width: 1280, height: 800 }]
] as const) {
	for (const [how, count] of [['one subagent', 1], ['an opened group of six', 6]] as const)
	test(`archiving a pinned session keeps the page up: ${how}, ${name}`, async ({ page }) => {
		await page.setViewportSize(size);
		await page.clock.install();
		await stubDrawer(page);
		let archived = false;
		let asked = 0;
		let refreshed = 0;
		// The live list answers late: it still holds what the full list has archived.
		await page.route(/\/api\/v1\/sessions(\?|$)/, (r) => {
			const all = r.request().url().includes('include_archived=true');
			if (all) asked++;
			if (all && archived) refreshed++;
			const state = all && archived ? 'archived' : 'active';
			return r.fulfill({ json: { sessions: [parent, ...kids(count, state), ...rest], parents: [], next_cursor: null, partial: false } });
		});
		let push = (_: object) => {};
		await page.routeWebSocket(/\/api\/v1\/ws(\?|$)/, (ws) => {
			push = (f) => ws.send(JSON.stringify(f));
		});
		await page.goto('/sessions');
		await expect(page.getByText('coordinator').first()).toBeVisible();
		await expect.poll(() => asked).toBeGreaterThan(0);
		if (count > 1) await page.locator('[data-journey="session-list"]').getByRole('button', { name: /6/ }).first().click();
		await expect(page.getByText('helper 1')).toHaveCount(1);
		archived = true;
		push({ type: 'session_deregistered', session_id: parent.id });
		// The list is asked for again two seconds after such a message.
		await expect
			.poll(
				async () => {
					await page.clock.fastForward(1000);
					return refreshed;
				},
				{ timeout: 15_000 }
			)
			.toBeGreaterThan(0);
		await page.waitForTimeout(500);
		await expect(page.getByText('coordinator').first()).toBeVisible();
		await expect(page.getByText(`helper ${count}`)).toHaveCount(1);
		await expect(page.getByText(/each_key_duplicate|Something went wrong/)).toHaveCount(0);
	});
}
