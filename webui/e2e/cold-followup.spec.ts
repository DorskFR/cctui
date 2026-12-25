import { expect, test, type Locator, type Page, type Request, type WebSocketRoute } from '@playwright/test';
import { resize, session, stubApi } from './tiles.fixture';

const HOUR = 3_600_000;
const SOURCE = {
	...session(0),
	name: 'cold source',
	bucket: 'done',
	account_name: 'acct-a',
	estimated_burst_tokens: 93_000,
	last_activity_at: new Date(Date.now() - 2 * HOUR).toISOString()
};
const SPAWNED = {
	...session(1),
	id: '00000000-0000-4000-8000-0000000000f1',
	name: 'follow-up',
	bucket: 'working',
	parent_id: SOURCE.id,
	metadata: { relation: 'followup' }
};
const INSTRUCTION = 'Carry on with the migration tests.';
const OFFLINE_MACHINE = {
	machine_id: 'm1',
	name: 'workbench',
	display_name: null,
	hue: null,
	liveness: 'offline',
	connected: false,
	last_seen_at: new Date(Date.now() - 2 * HOUR).toISOString(),
	resources: null,
	updated_at: null
};
const OFFLINE_NOTICE = 'workbench is offline — Send queues the follow-up until it reconnects';

interface Stub {
	/** What the server does with the next follow-up. */
	answer: 'starts' | 'refuses' | 'never registers';
	followups: Request[];
	archived: string[];
	spawns: Request[];
	socket: () => WebSocketRoute;
}

async function stubCold(page: Page, opts: { offline?: boolean } = {}): Promise<Stub> {
	const sessions: unknown[] = [SOURCE];
	await stubApi(page, sessions);
	const stub: Stub = {
		answer: 'starts',
		followups: [],
		archived: [],
		spawns: [],
		socket: () => {
			throw new Error('the page never opened its socket');
		}
	};
	await page.routeWebSocket('**/api/v1/ws', (ws) => {
		ws.onMessage(() => {});
		stub.socket = () => ws;
	});
	if (opts.offline)
		await page.route(
			(url) => url.pathname === '/api/v1/machines/resources',
			(route) => route.fulfill({ json: [OFFLINE_MACHINE] })
		);
	await page.route(
		(url) => url.pathname === `/api/v1/sessions/${SPAWNED.id}`,
		(route) => route.fulfill({ json: SPAWNED })
	);
	await page.route(
		(url) => /^\/api\/v1\/sessions\/[^/]+\/followup$/.test(url.pathname),
		(route) => {
			stub.followups.push(route.request());
			if (stub.answer === 'refuses') return route.fulfill({ status: 502, json: { error: 'no daemon on m1' } });
			if (opts.offline)
				return route.fulfill({
					status: 202,
					json: {
						followup_id: 'f-1',
						from: SOURCE.id,
						to: null,
						state: 'queued',
						error: null,
						queued_session_id: 'q-1'
					}
				});
			if (stub.answer === 'starts') sessions.push(SPAWNED);
			return route.fulfill({
				status: 202,
				json: { followup_id: `f-${stub.followups.length}`, from: SOURCE.id, to: null, state: 'pending', error: null }
			});
		}
	);
	await page.route(
		(url) => url.pathname === '/api/v1/sessions/spawn',
		(route) => {
			stub.spawns.push(route.request());
			return route.fulfill({ status: 500, json: { error: 'the cold send must not spawn' } });
		}
	);
	await page.route(
		(url) => /^\/api\/v1\/sessions\/[^/]+\/archive$/.test(url.pathname),
		(route) => {
			stub.archived.push(new URL(route.request().url()).pathname.split('/')[4]);
			return route.fulfill({ status: 204, body: '' });
		}
	);
	return stub;
}

const superseded = (n: number) => JSON.stringify({
	type: 'session_superseded',
	followup_id: `f-${n}`,
	from: SOURCE.id,
	to: SPAWNED.id,
	reason: 'cold',
	instruction: INSTRUCTION,
	archived: true,
	archive_error: null,
	at: new Date().toISOString()
});

async function openSource(page: Page) {
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await page.locator('[data-journey="composer"]').waitFor();
}

const drawer = (page: Page) => page.locator('[data-journey="conversation"]');
const send = (scope: Page | Locator) =>
	scope.locator('[data-journey="composer"] [data-tsu="SplitButton"] .split-main button');
const message = (scope: Page | Locator) => scope.locator('[data-journey="composer"] textarea').first();
const markers = (scope: Page | Locator) => scope.locator('[data-journey="followup-marker"]');

async function tag(page: Page) {
	await drawer(page).evaluate((el) => (el.dataset.probe = 'kept'));
	return page.evaluate(() => history.length);
}

async function expectPosted(page: Page, stub: Stub, n = 1) {
	await expect.poll(() => stub.followups.length, { timeout: 20_000 }).toBe(n);
	expect(new URL(stub.followups[n - 1].url()).pathname).toBe(`/api/v1/sessions/${SOURCE.id}/followup`);
	expect(stub.followups[n - 1].postDataJSON()).toEqual({
		instruction: INSTRUCTION,
		reason: 'cold',
		archive_source: true,
		idempotency_key: expect.stringMatching(/^[0-9a-f-]{36}$/)
	});
	await expect(markers(page)).toHaveCount(1);
	await expect(page.locator('dialog[open]')).toHaveCount(0);
	expect(stub.spawns).toEqual([]);
	expect(stub.archived).toEqual([]);
}

async function expectSwappedInPlace(page: Page, stub: Stub, historyLength: number, n = 1) {
	await expectPosted(page, stub, n);
	await expect(message(page)).toHaveValue('');
	stub.socket().send(superseded(n));
	await expect(page).toHaveURL(new RegExp(`/sessions/${SPAWNED.id}`), { timeout: 20_000 });
	await expect(markers(page)).toHaveCount(1);
	await expect(markers(page).first()).toHaveAttribute('data-followup-to', SPAWNED.id);
	await expect(drawer(page).getByText(INSTRUCTION)).toBeVisible();
	await expect(drawer(page)).toHaveAttribute('data-probe', 'kept');
	expect(await page.evaluate(() => history.length)).toBe(historyLength);
	expect(stub.archived).toEqual([]);
}

test.describe('desktop', () => {
	test.use({ viewport: { width: 1536, height: 900 } });

	test('Enter on a cold session posts the follow-up and swaps to it in place', async ({ page }) => {
		test.setTimeout(60_000);
		const stub = await stubCold(page);
		await openSource(page);
		await expect(send(page)).toContainText('Follow-up ❄️ ~93');
		await expect(page.getByTestId('cold-offer')).toContainText('Send here instead');
		await expect(offlineNotice(page), 'the machine is online').toHaveCount(0);
		const historyLength = await tag(page);
		await message(page).fill(INSTRUCTION);
		await message(page).press('Enter');
		await expectSwappedInPlace(page, stub, historyLength);
	});

	test('Shift+Enter inserts a newline, a refused or failed follow-up gives the text back, and Meta+Enter and Control+Enter launch like Enter', async ({ page }) => {
		test.setTimeout(60_000);
		const stub = await stubCold(page);
		await openSource(page);
		const historyLength = await tag(page);
		await test.step('Shift+Enter', async () => {
			await expect(send(page)).toContainText('Follow-up');
			await message(page).fill(INSTRUCTION);
			await message(page).press('Shift+Enter');
			await message(page).pressSequentially('more');
			await expect(message(page)).toHaveValue(`${INSTRUCTION}\nmore`);
			expect(stub.followups).toHaveLength(0);
		});
		await test.step('refused', async () => {
			stub.answer = 'refuses';
			await message(page).fill(INSTRUCTION);
			await send(page).click();
			await expect.poll(() => stub.followups.length).toBe(1);
			await expect(page.getByText(/no daemon on m1/)).toBeVisible();
			await expect(message(page)).toHaveValue(INSTRUCTION);
			await expect(markers(page)).toHaveCount(0);
			expect(stub.archived).toEqual([]);
			expect(page.url()).not.toContain(SPAWNED.id);
		});
		await test.step('Meta+Enter, then the worker never registers', async () => {
			stub.answer = 'never registers';
			await message(page).fill(INSTRUCTION);
			await message(page).press('Meta+Enter');
			await expectPosted(page, stub, 2);
			await expect(message(page)).toHaveValue('');
			stub.socket().send(
				JSON.stringify({
					type: 'followup_failed',
					followup_id: 'f-2',
					from: SOURCE.id,
					reason: 'cold',
					instruction: INSTRUCTION,
					error: 'worker never registered'
				})
			);
			await expect(page.getByText(/worker never registered/)).toBeVisible();
			await expect(message(page)).toHaveValue(INSTRUCTION);
			await expect(markers(page)).toHaveCount(0);
			expect(page.url()).not.toContain(SPAWNED.id);
		});
		await test.step('Control+Enter', async () => {
			stub.answer = 'starts';
			await message(page).fill(INSTRUCTION);
			await message(page).press('Control+Enter');
			await expectSwappedInPlace(page, stub, historyLength, 3);
		});
	});

	test('the Send menu offers Send here and the options modal above the schedule items', async ({ page }) => {
		const stub = await stubCold(page);
		await openSource(page);
		await message(page).fill(INSTRUCTION);
		await page.locator('[data-journey="composer"] [data-tsu="SplitButton"] .split-caret button').click();
		const items = page.getByRole('menuitem');
		await expect(items.nth(0)).toContainText('Send here (rebuild cache, ~93');
		await expect(items.nth(1)).toContainText('Follow-up with options');
		await items.nth(1).click();
		await expect(page.locator('dialog[open]').getByLabel('Archive the source session after launch')).toBeChecked();
		// The follow-up form replaces the conversation; closing it must not close the form.
		await expect(drawer(page)).toHaveCount(0);
		await expect(page.locator('dialog[open]')).toHaveCount(1);
		expect(stub.followups).toHaveLength(0);
	});
});

test.describe('mobile', () => {
	test.use({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });

	test('tapping Send on a cold session posts the follow-up and swaps in place, no modal', async ({ page }) => {
		test.setTimeout(60_000);
		const stub = await stubCold(page);
		await openSource(page);
		await expect(send(page)).toContainText('Follow-up');
		const historyLength = await tag(page);
		await message(page).fill(INSTRUCTION);
		await send(page).tap();
		await expectSwappedInPlace(page, stub, historyLength);
	});
});

const toastList = (page: Page) => page.locator('[data-tsu="Toaster"] .toast');
const offlineNotice = (page: Page) => page.getByTestId('machine-offline');

async function expectQueued(page: Page, stub: Stub) {
	await expect.poll(() => stub.followups.length, { timeout: 20_000 }).toBe(1);
	await expect(message(page)).toHaveValue('');
	await expect(toastList(page)).toHaveCount(1);
	await expect(toastList(page)).toContainText('Follow-up queued until workbench reconnects');
	await expect(markers(page)).toHaveCount(0);
	await expect(page.locator('dialog[open]')).toHaveCount(0);
	expect(stub.spawns).toEqual([]);
	expect(stub.archived).toEqual([]);
	expect(page.url()).toContain(SOURCE.id);
}

async function noSidewaysScroll(page: Page) {
	const { scrollW, winW } = await page.evaluate(() => ({
		scrollW: (document.scrollingElement ?? document.documentElement).scrollWidth,
		winW: window.innerWidth
	}));
	expect(scrollW).toBeLessThanOrEqual(winW);
}

test.describe('offline machine', () => {
	test.use({ viewport: { width: 1280, height: 800 } });

	test('the composer says the machine is offline and Send queues the follow-up', async ({ page }, testInfo) => {
		test.setTimeout(60_000);
		const stub = await stubCold(page, { offline: true });
		await openSource(page);
		await expect(offlineNotice(page)).toHaveText(OFFLINE_NOTICE);
		await message(page).fill(INSTRUCTION);
		await expect(send(page)).toBeEnabled();
		await page
			.locator('[data-journey="composer"]')
			.screenshot({ path: testInfo.outputPath('composer-offline-1280.png') });
		await send(page).click();
		await expectQueued(page, stub);
		expect(stub.followups[0].postDataJSON()).toMatchObject({ instruction: INSTRUCTION, reason: 'cold' });
	});
});

const WIDTHS = [360, 390];

test.describe('offline machine on a phone', () => {
	test.use({ viewport: { width: WIDTHS[0], height: 844 }, isMobile: true, hasTouch: true });

	test('the notice fits and tapping Send queues the follow-up', async ({ page }, testInfo) => {
		test.setTimeout(60_000);
		const stub = await stubCold(page, { offline: true });
		await openSource(page);
		await expect(offlineNotice(page)).toHaveText(OFFLINE_NOTICE);
		await message(page).fill(INSTRUCTION);
		for (const width of WIDTHS) {
			await resize(page, { width, height: 844 });
			await expect(offlineNotice(page)).toHaveText(OFFLINE_NOTICE);
			await noSidewaysScroll(page);
			await page
				.locator('[data-journey="composer"]')
				.screenshot({ path: testInfo.outputPath(`composer-offline-${width}.png`) });
			await send(page).tap({ trial: true });
		}
		await send(page).tap();
		await expectQueued(page, stub);
		for (const width of WIDTHS) {
			await resize(page, { width, height: 844 });
			await noSidewaysScroll(page);
		}
	});
});
