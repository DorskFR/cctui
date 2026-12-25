import { expect, test } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const SESSIONS = [session(0), session(1), session(2)];
const LIST = '[data-journey="session-list"]';

for (const from of ['stored', 'linked'] as const) {
	test(`a ${from} tiles view opens the list`, async ({ page }) => {
		const errors = watch(page);
		await page.setViewportSize({ width: 1680, height: 1000 });
		await stubApi(page, SESSIONS);
		if (from === 'stored')
			await page.addInitScript(() => localStorage.setItem('cctui_list_view', 'tiles'));
		await page.goto(from === 'stored' ? '/sessions' : '/sessions?view=tiles');
		await expect(page.locator(LIST)).toBeVisible();
		await expect(page.locator(`[data-session-id="${SESSIONS[0].id}"]`)).toBeVisible();
		const views = page.locator('[data-journey="view"] button');
		await expect(views).toHaveCount(2);
		await expect(views.first()).toHaveAttribute('aria-checked', 'true');
		await expect(page).toHaveURL(/\/sessions$/);
		expect(errors).toEqual([]);
	});
}
