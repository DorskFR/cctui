import { expect, test, type Page } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const sessions = [1, 2, 3, 4, 5, 6].map(session);
const id = (i: number) => sessions[i - 1].id;

type SessionList = { sort: string; sortDir: string; sectionSorts: Record<string, { sort: string }> };

async function persistSettings(page: Page) {
	const server: { data: { sessionList?: SessionList } } = { data: {} };
	let revision = 0;
	await page.route('**/api/v1/settings', async (route) => {
		if (route.request().method() === 'PUT') {
			server.data = (route.request().postDataJSON() as typeof server).data;
			revision++;
		}
		await route.fulfill({ json: { version: 1, data: server.data, revision: String(revision) } });
	});
	return () => server.data.sessionList;
}

const rows = (page: Page, key: string) =>
	page
		.locator(`[data-journey="section"][data-journey-key="${key}"] [data-session-id]`)
		.evaluateAll((els) => els.map((e) => (e as HTMLElement).dataset.sessionId));

async function pick(page: Page, trigger: string, field: string) {
	await page.locator(trigger).click();
	await page
		.getByRole('menuitemcheckbox', { name: field, exact: true })
		.filter({ visible: true })
		.click();
	await expect(page.getByRole('menuitemcheckbox').filter({ visible: true })).toHaveCount(0);
}

const groupSort = (key: string) =>
	`[data-journey="section"][data-journey-key="${key}"] [data-journey="group-sort"]`;

test('the default sort and the tiles sort can be changed and survive a reload', async ({
	page
}, info) => {
	const errors = watch(page);
	await stubApi(page, sessions);
	const saved = await persistSettings(page);
	await page.setViewportSize({ width: 1600, height: 900 });
	await page.goto('/sessions?view=list');
	const defaultSort = page.locator('[data-journey="default-sort"]');
	await expect(defaultSort).toHaveText(/Default sort: Recent activity/);
	expect(await rows(page, 'working')).toEqual([id(3), id(6)]);
	expect(await rows(page, 'blocked')).toEqual([id(1), id(4)]);

	await pick(page, groupSort('working'), 'Created');
	await pick(page, groupSort('working'), 'Created');
	expect(await rows(page, 'working')).toEqual([id(6), id(3)]);

	await pick(page, '[data-journey="default-sort"]', 'Name');
	await pick(page, '[data-journey="default-sort"]', 'Name');
	await expect(defaultSort).toHaveText(/Default sort: Name/);
	await expect(defaultSort.getByLabel('Descending')).toBeVisible();
	expect(await rows(page, 'blocked')).toEqual([id(4), id(1)]);
	expect(await rows(page, 'working')).toEqual([id(6), id(3)]);
	await page.screenshot({ path: info.outputPath('default-sort-list.png') });

	await expect
		.poll(() => saved())
		.toMatchObject({ sort: 'name', sortDir: 'desc', sectionSorts: { working: { sort: 'created' } } });
	await page.reload();
	await expect(defaultSort).toHaveText(/Default sort: Name/);
	await expect(defaultSort.getByLabel('Descending')).toBeVisible();
	expect(await rows(page, 'blocked')).toEqual([id(4), id(1)]);
	expect(await rows(page, 'working')).toEqual([id(6), id(3)]);

	await page.goto('/sessions?view=tiles');
	const tilesSort = page.locator('[data-journey="tiles-sort"]');
	await expect(tilesSort).toHaveText(/Sort: Name/);
	await pick(page, '[data-journey="tiles-sort"]', 'Created');
	await expect(tilesSort).toHaveText(/Sort: Created/);
	await page.screenshot({ path: info.outputPath('tiles-sort.png') });

	await expect
		.poll(() => saved()?.sectionSorts['view:tiles'])
		.toMatchObject({ sort: 'created' });
	await page.reload();
	await expect(tilesSort).toHaveText(/Sort: Created/);

	await page.goto('/sessions?view=list');
	await expect(defaultSort).toHaveText(/Default sort: Name/);
	expect(errors).toEqual([]);
});

test('on a phone the default sort lives in the ⋯ menu and search keeps its width', async ({
	page
}, info) => {
	const errors = watch(page);
	await stubApi(page, sessions);
	const saved = await persistSettings(page);
	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto('/sessions?view=list');
	const search = page.locator('[data-journey="search"] input');
	await expect(search).toBeVisible();
	expect((await search.boundingBox())!.width).toBeGreaterThanOrEqual(160);
	await expect(page.locator('[data-journey="default-sort"]').filter({ visible: true })).toHaveCount(0);
	await page.screenshot({ path: info.outputPath('after-390.png') });
	expect(await rows(page, 'blocked')).toEqual([id(1), id(4)]);

	const sortRows = page.locator('[data-journey="display-options"] [data-journey="default-sort"]');
	const name = sortRows.getByRole('menuitemcheckbox', { name: 'Name', exact: true });
	for (let i = 0; i < 2; i++) {
		if (!(await sortRows.isVisible())) await page.locator('[data-journey="options"]').click();
		await name.click();
	}
	await expect(name).toHaveAttribute('aria-checked', 'true');
	await expect(sortRows.getByRole('menuitemcheckbox', { checked: true })).toHaveCount(1);
	await page.screenshot({ path: info.outputPath('after-390-menu.png') });
	expect(await rows(page, 'blocked')).toEqual([id(4), id(1)]);
	expect(await rows(page, 'working')).toEqual([id(6), id(3)]);
	await expect.poll(() => saved()).toMatchObject({ sort: 'name', sortDir: 'desc' });

	await page.keyboard.press('Escape');
	await page.setViewportSize({ width: 1600, height: 900 });
	const inline = page.locator('[data-journey="default-sort"]').filter({ visible: true });
	await expect(inline).toHaveText(/Default sort: Name/);
	await page.screenshot({ path: info.outputPath('after-1600.png') });
	expect(errors).toEqual([]);
});
