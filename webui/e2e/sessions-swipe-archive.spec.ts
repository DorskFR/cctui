import { type CDPSession, type Locator, type Page, expect, test } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const parent = { ...session(1), name: 'parent session' };
const child = { ...session(2), name: 'child agent', parent_id: parent.id };
const other = { ...session(3), name: 'other session' };
const sessions = [parent, child, other];

test.use({ hasTouch: true });

const OWN_BOXES =
	'[data-session-id], .title, .cwd, .branch, .preview, .body, .l1, .l2, .m1, .m2, .time, .where, .activity, .act-detail';

const rowOf = (page: Page, id: string) =>
	page.locator('.sc-wrap').filter({ has: page.locator(`[data-session-id="${id}"]`) });

const touch = (cdp: CDPSession, type: 'touchStart' | 'touchMove' | 'touchEnd', x = 0, y = 0) =>
	cdp.send('Input.dispatchTouchEvent', { type, touchPoints: type === 'touchEnd' ? [] : [{ x, y }] });

async function swipeToArchive(page: Page, cdp: CDPSession, id: string) {
	const row = rowOf(page, id);
	await row.scrollIntoViewIfNeeded();
	const box = (await row.boundingBox())!;
	const y = box.y + box.height / 2;
	const x0 = box.x + box.width * 0.8;
	const travel = box.width * 0.6;

	const { checked, notPanY } = await row.evaluate((wrap, sel) => {
		const nodes = [wrap, ...wrap.querySelectorAll(sel)];
		return {
			checked: nodes.length,
			notPanY: nodes
				.filter((n) => getComputedStyle(n).touchAction !== 'pan-y')
				.map((n) => n.getAttribute('class') || n.tagName)
		};
	}, OWN_BOXES);
	expect(checked).toBeGreaterThan(3);
	expect(notPanY, 'the row and its clipped text boxes keep pan-y').toEqual([]);

	await touch(cdp, 'touchStart', x0, y);
	for (let i = 1; i <= 12; i++) await touch(cdp, 'touchMove', x0 - (travel * i) / 12, y);

	await expect(row.locator('.swipe-reveal')).toBeVisible();
	await expect(row.locator('.swipe-reveal')).toContainText(/archive/i);
	const shift = await row
		.locator(`[data-session-id="${id}"]`)
		.evaluate((card) => new DOMMatrix(getComputedStyle(card).transform).m41);
	expect(shift).toBeLessThan(-box.width * 0.4);

	const archived = page.waitForRequest(
		(r) => r.method() === 'POST' && new URL(r.url()).pathname === `/api/v1/sessions/${id}/archive`
	);
	await touch(cdp, 'touchEnd');
	await archived;
}

async function open(page: Page, path: string, settings: Record<string, unknown>) {
	const errors = watch(page);
	await stubApi(page, sessions, { settings });
	await page.goto(path);
	await rowOf(page, other.id).waitFor();
	return { errors, cdp: await page.context().newCDPSession(page) };
}

const pageErrors = (errors: string[]) => errors.filter((e) => e.startsWith('pageerror'));

for (const { width, height, density } of [
	{ width: 504, height: 506, density: 'compact' },
	{ width: 390, height: 844, density: 'normal' }
]) {
	test(`swipe archives a top-level and a child row at ${width}px (${density})`, async ({ page }) => {
		await page.setViewportSize({ width, height });
		const { errors, cdp } = await open(page, '/sessions?view=list', { sessionList: { density } });
		await expect(rowOf(page, child.id)).toBeVisible();

		await swipeToArchive(page, cdp, other.id);
		await swipeToArchive(page, cdp, child.id);
		expect(pageErrors(errors)).toEqual([]);
	});
}

test('swipe archives a card in the card view at 390px', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const { errors, cdp } = await open(page, '/sessions?view=grid', {});
	await swipeToArchive(page, cdp, other.id);
	expect(pageErrors(errors)).toEqual([]);
});

test('swipe archives rows beside a docked open session', async ({ page }) => {
	await page.setViewportSize({ width: 1100, height: 800 });
	const { errors, cdp } = await open(page, `/sessions/${parent.id}`, {
		conversationDock: { enabled: true, side: 'right' },
		sessionList: { density: 'compact' }
	});
	await expect(page.locator('[data-journey="conversation-dock"]')).toBeVisible();

	await swipeToArchive(page, cdp, other.id);
	await swipeToArchive(page, cdp, child.id);
	expect(pageErrors(errors)).toEqual([]);
});
