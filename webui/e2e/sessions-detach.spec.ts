import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SHOTS = process.env.DETACH_SHOTS;
const PARENT = { ...session(1), name: 'orchestrator' };
// The blocked section is never folded.
const CHILD = {
	...session(4),
	name: 'newsletter',
	parent_id: PARENT.id,
	metadata: { relation: 'subagent' } as Record<string, unknown>
};

async function shot(page: Page, name: string) {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png` });
}

for (const [device, viewport] of [
	['desktop', { width: 1280, height: 800 }],
	['phone', { width: 390, height: 844 }]
] as const) {
	test(`${device}: Detach gives a child its own row and names who started it`, async ({ page }) => {
		await page.setViewportSize(viewport);
		const child = { ...CHILD };
		await stubApi(page, [PARENT, child]);
		let posted = 0;
		await page.route(`**/api/v1/sessions/${CHILD.id}/detach`, async (route) => {
			posted += 1;
			child.metadata = { relation: 'detached' };
			await route.fulfill({ status: 204 });
		});
		await page.goto(`/sessions/${CHILD.id}`);
		const header = page.locator('[data-journey="header"]');
		await header.waitFor();
		await expect(page.getByTestId('started-by')).toHaveCount(0);

		await header.getByRole('button', { name: 'More actions' }).focus();
		await page.keyboard.press('Enter');
		const entry = page.getByRole('menuitem', { name: 'Detach' });
		await expect(entry).toBeVisible();
		await shot(page, `${device}-menu`);
		await entry.focus();
		await page.keyboard.press('Enter');

		await expect.poll(() => posted).toBe(1);
		const origin = page.getByTestId('started-by');
		await expect(origin).toHaveText('Started by orchestrator');
		await expect(origin.getByRole('link')).toHaveAttribute('href', `/sessions/${PARENT.id}`);
		const overflow = await header.locator('.dbar').evaluate((el) => el.scrollWidth - el.clientWidth);
		expect(overflow).toBeLessThanOrEqual(1);
		await shot(page, `${device}-detached`);

		await page.goto('/sessions');
		await page.locator('[data-journey="search"]').waitFor();
		await shot(page, `${device}-list`);
		await expect(page.getByText('newsletter').first()).toBeVisible();
		await expect(page.getByText('↳')).toHaveCount(0);
		await shot(page, `${device}-list`);
	});
}
