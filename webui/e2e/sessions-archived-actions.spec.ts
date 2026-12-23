import { expect, test, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SHOTS = process.env.ARCHIVED_SHOTS_DIR;

const archived = (adapter_id: string) => ({
	...session(0),
	name: 'archived source',
	adapter_id,
	status: 'archived',
	bucket: 'done',
	liveness: 'offline'
});

async function open(page: Page, adapter: string, width: number) {
	const source = archived(adapter);
	await stubApi(page, [source]);
	await page.route(
		(url) => url.pathname === `/api/v1/sessions/${source.id}/brief`,
		(route) => route.fulfill({ json: { markdown: '**User:**\n\nhi', sessions: null } })
	);
	await page.setViewportSize({ width, height: 844 });
	await page.goto(`/sessions?session=${source.id}`);
	const composer = page.locator('[data-journey="composer"]');
	await composer.getByRole('button', { name: 'New from same script' }).waitFor();
	return composer;
}

for (const width of [390, 1440]) {
	test(`${width}px: the archived actions fit, with one primary, and Follow-up opens the prefilled form`, async ({
		page
	}) => {
		const composer = await open(page, 'claude-code', width);
		const buttons = composer.getByRole('button');
		if (SHOTS) await composer.screenshot({ path: `${SHOTS}/archived-composer-${width}.png` });
		await expect(buttons).toHaveText(['New from same script', 'Fork', 'Resume', 'Follow-up']);
		await expect(composer.locator('.btn-primary')).toHaveText(['Follow-up']);
		const outer = (await composer.boundingBox())!;
		for (const b of await buttons.all()) {
			const r = (await b.boundingBox())!;
			expect(r.x).toBeGreaterThanOrEqual(outer.x);
			expect(r.x + r.width).toBeLessThanOrEqual(outer.x + outer.width);
		}

		await composer.getByRole('button', { name: 'Follow-up' }).click();
		const form = page.locator('dialog[open]');
		await expect(form.locator('textarea').first()).toHaveValue(/hi[\s\S]*Continue from this\.$/);
	});
}

test('a harness that can neither fork nor resume offers the follow-up alone beside the script', async ({ page }) => {
	const composer = await open(page, 'opencode', 1440);
	await expect(composer.getByRole('button')).toHaveText(['New from same script', 'Follow-up']);
});
