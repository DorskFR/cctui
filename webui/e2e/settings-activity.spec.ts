import { expect, test, type Page } from '@playwright/test';
import { ALL_FEATURES } from '../src/lib/features.fixture';
import { visit } from './drawer.fixture';
import { stubApi, watch } from './tiles.fixture';

const PRESET = '0b5e6c1a-2f7d-4c1e-9d3a-6f2b8e4a1c90';
const HOUR = 3_600_000;
const ago = (h: number) => new Date(Date.now() - h * HOUR).toISOString();

const inboxEvent = (id: string, status: string, hoursAgo: number, extra: Record<string, unknown> = {}) => ({
	id,
	lane_id: 'lane-1',
	lane_key: `preset:${PRESET}:default`,
	source: 'schedule',
	source_id: null,
	body: `nightly run ${id}`,
	payload: null,
	status,
	not_before: ago(hoursAgo),
	expires_at: null,
	attempts: 1,
	last_error: null,
	batch_id: null,
	delivered_session_id: null,
	delivered_as: null,
	created_at: ago(hoursAgo),
	delivered_at: null,
	...extra
});

const eventRow = (id: number, hoursAgo: number) => ({
	id,
	occurred_at: ago(hoursAgo),
	kind: 'session.ended',
	severity: 'info',
	session_id: null,
	machine_id: null,
	user_id: null,
	actor: 'daemon',
	summary: `session ${id} ended`,
	detail: { session_name: `Session number ${id}` }
});

const dismissedNotice = {
	id: 'n-1',
	user_id: 'u1',
	kind: 'outcome_result',
	severity: 'info',
	session_id: null,
	machine_id: null,
	subject_kind: null,
	subject_id: null,
	collapse_key: null,
	title: 'Release 1.2 shipped',
	body: null,
	tags: null,
	actions: [],
	state: 'resolved',
	repeat_count: 1,
	decision: 'dismissed',
	decision_note: null,
	acted_channel: null,
	acted_by: null,
	resolved_reason: 'dismissed',
	created_at: ago(3),
	updated_at: ago(3),
	read_at: null,
	acted_at: null,
	resolved_at: ago(3),
	expires_at: null
};

const failedDispatch = {
	session_id: 'd-1',
	dispatcher: 'k8s',
	name: 'Deploy preview',
	reason: 'never_registered',
	detail: 'pod never started',
	dispatched_at: ago(30)
};

interface Calls {
	retried: string[];
	cancelled: string[];
	dismissed: string[];
	activity: URLSearchParams[];
}

const deadInbox = inboxEvent('i-dead', 'dead', 2, { last_error: 'the lane has no live session' });
const okInbox = inboxEvent('i-ok', 'delivered', 1, { delivered_session_id: 'a881d085', delivered_as: 'spawn' });
const OLDEST = 'event:1';

const ITEMS = [
	{ key: 'inbox:i-dead', kind: 'inbox', state: 'failed', at: deadInbox.created_at, inbox: deadInbox },
	{ key: 'dispatch:d-1', kind: 'dispatch', state: 'failed', at: failedDispatch.dispatched_at, dispatch: failedDispatch },
	{ key: 'inbox:i-ok', kind: 'inbox', state: 'ok', at: okInbox.created_at, inbox: okInbox },
	{ key: 'notification:n-1', kind: 'notification', state: 'cancelled', at: dismissedNotice.created_at, notification: dismissedNotice },
	{ key: 'event:3', kind: 'event', state: 'ok', at: eventRow(3, 4).occurred_at, event: eventRow(3, 4) },
	{ key: 'event:2', kind: 'event', state: 'ok', at: eventRow(2, 5).occurred_at, event: eventRow(2, 5) },
	{ key: OLDEST, kind: 'event', state: 'ok', at: eventRow(1, 50).occurred_at, event: eventRow(1, 50) }
];

/** Filters like the server and serves the oldest event on a second page. */
function activityPage(q: URLSearchParams) {
	const kinds = q.get('kind')?.split(',');
	const states = q.get('state')?.split(',');
	const rank = (i: (typeof ITEMS)[number]) => (q.get('order') === 'problems' && i.state === 'failed' ? 1 : 0);
	const all = ITEMS.filter((i) => (!kinds || kinds.includes(i.kind)) && (!states || states.includes(i.state))).sort(
		(a, b) => rank(b) - rank(a) || Date.parse(b.at) - Date.parse(a.at)
	);
	const strip = ({ key: _key, ...item }: (typeof ITEMS)[number]) => item;
	if (q.get('cursor') === 'older') return { items: all.filter((i) => i.key === OLDEST).map(strip), next: null };
	const first = all.filter((i) => i.key !== OLDEST);
	return { items: first.map(strip), next: first.length < all.length ? 'older' : null };
}

async function stub(page: Page): Promise<Calls> {
	const calls: Calls = { retried: [], cancelled: [], dismissed: [], activity: [] };
	await stubApi(page, []);
	await page.route('**/api/v1/**', async (route) => {
		const url = new URL(route.request().url());
		const path = url.pathname.replace('/api/v1', '');
		const method = route.request().method();
		const json = (body: unknown) => route.fulfill({ json: body });
		if (path === '/capabilities')
			return json({ distribution: 'full', workspace: true, experimental: false, features: ALL_FEATURES, switchable: ALL_FEATURES });
		if (path === '/presets') return json([{ id: PRESET, name: 'Nightly CI triage' }]);
		if (path === '/activity') {
			calls.activity.push(url.searchParams);
			return json(activityPage(url.searchParams));
		}
		if (/^\/inbox\/events\/[^/]+$/.test(path) && method === 'DELETE') {
			calls.cancelled.push(path.split('/')[3]);
			return route.fulfill({ status: 204 });
		}
		if (/^\/inbox\/events\/[^/]+\/retry$/.test(path)) {
			calls.retried.push(path.split('/')[3]);
			return route.fulfill({ status: 204 });
		}
		if (path === '/dispatch-records/failed') return json([failedDispatch]);
		if (/^\/dispatch-records\/[^/]+\/dismiss$/.test(path)) {
			calls.dismissed.push(path.split('/')[2]);
			return route.fulfill({ status: 204 });
		}
		if (path === '/notifications') return json({ notifications: [dismissedNotice], unread: 0, has_more: false });
		return route.fallback();
	});
	return calls;
}

const rows = (page: Page) => page.locator('[data-journey="activity-row"]');
const row = (page: Page, key: string) => page.locator(`[data-journey="activity-row"][data-key="${key}"]`);

test.describe('activity log', () => {
	test.use({ viewport: { width: 1280, height: 900 } });

	test('lists the server-merged log, failures first, by human name, pages older entries, and acts on failed rows only', async ({ page }) => {
		const errors = watch(page);
		const calls = await stub(page);
		await page.goto('/activity');

		const problems = page.locator('[data-journey="activity-problems"]');
		await expect(problems.locator('[data-journey="activity-row"]')).toHaveCount(2);
		await expect(problems.locator('[data-journey="activity-row"]').first()).toHaveAttribute('data-key', 'inbox:i-dead');
		await expect(row(page, 'dispatch:d-1')).toHaveAttribute('data-state', 'failed');

		await expect(row(page, 'inbox:i-dead')).toContainText('Nightly CI triage');
		await expect(row(page, 'inbox:i-dead').locator('[title]').filter({ hasText: 'Nightly CI triage' })).toHaveAttribute(
			'title',
			`preset:${PRESET}:default`
		);
		await expect(page.locator('main')).not.toContainText(PRESET);

		await page.getByRole('button', { name: /Everything else/ }).click();
		for (const key of ['inbox:i-ok', 'event:3', 'event:2', 'notification:n-1']) await expect(row(page, key)).toBeVisible();
		await expect(row(page, 'notification:n-1')).toContainText('Release 1.2 shipped');
		await expect(row(page, 'notification:n-1')).toHaveAttribute('data-state', 'cancelled');
		expect(calls.activity[0].get('order')).toBe('problems');
		expect(calls.activity[0].has('kind')).toBe(false);

		await expect(row(page, 'inbox:i-ok').getByRole('button')).toHaveCount(0);
		await expect(row(page, 'event:1')).toHaveCount(0);
		await page.locator('[data-journey="activity-load-more"]').getByRole('button').click();
		await expect(row(page, 'event:1')).toBeVisible();
		expect(calls.activity.map((q) => q.get('cursor')).filter(Boolean)).toEqual(['older']);
		expect(errors).toEqual([]);

		await test.step('Retry, Details and Dismiss, with the dispatch card as details', async () => {
			const dead = row(page, 'inbox:i-dead');
			await dead.getByRole('button', { name: 'Details' }).click();
			await expect(dead.locator('[data-journey="activity-detail"]')).toHaveText('the lane has no live session');
			await dead.getByRole('button', { name: 'Retry' }).click();
			await expect.poll(() => calls.retried).toEqual(['i-dead']);
			await dead.getByRole('button', { name: 'Dismiss' }).click();
			await expect.poll(() => calls.cancelled).toEqual(['i-dead']);

			const failure = row(page, 'dispatch:d-1');
			await failure.getByRole('button', { name: 'Details' }).click();
			await expect(failure.locator('[data-journey="activity-detail"]')).toContainText('Deploy preview');
			await failure.getByRole('button', { name: 'Dismiss' }).first().click();
			await expect.poll(() => calls.dismissed).toEqual(['d-1']);
		});
	});

	test('filters by kind and state through the URL and on the server', async ({ page }) => {
		const calls = await stub(page);
		await page.goto('/activity?kind=notification');
		await expect(rows(page)).toHaveCount(1);
		await expect(rows(page).first()).toHaveAttribute('data-kind', 'notification');

		expect(calls.activity.at(-1)?.get('kind')).toBe('notification');

		await page.goto('/activity?state=failed');
		await expect(rows(page)).toHaveCount(2);
		expect(calls.activity.at(-1)?.get('state')).toBe('failed');
		expect(calls.activity.at(-1)?.get('order')).toBe('time');
		for (const r of await rows(page).all()) await expect(r).toHaveAttribute('data-state', 'failed');

		await page.getByRole('button', { name: 'Clear filters' }).click();
		await expect(page).toHaveURL(/\/activity$/);
	});

	test('the old addresses open the Activity page filtered on their kind', async ({ page }) => {
		await stub(page);
		for (const [from, kind] of [
			['/inbox', 'inbox'],
			['/events', 'event'],
			['/dispatch-failures?record=d-1', 'dispatch']
		] as const)
			await test.step(from, async () => {
				// One is opened inside the app; the link to a record comes from outside.
				if (kind === 'event') await visit(page, from);
				else await page.goto(from);
				await expect(page).toHaveURL(new RegExp(`/activity\\?.*kind=${kind}`));
				await expect(rows(page).first()).toHaveAttribute('data-kind', kind);
				if (kind === 'dispatch') {
					await expect(row(page, 'dispatch:d-1')).toHaveClass(/focused/);
					await expect(row(page, 'dispatch:d-1').locator('[data-journey="activity-detail"]')).toBeVisible();
				}
			});
	});

	test('keeps its header and reports the failure when the log request fails', async ({ page }) => {
		await stub(page);
		await page.route(/\/api\/v1\/activity(\?|$)/, (route) => route.fulfill({ status: 500, json: { error: 'boom' } }));
		await page.goto('/activity');
		await expect(page.locator('main [data-pagehead] h1')).toHaveText('Activity');
		await expect(page.getByText(/Couldn't load Activity/)).toBeVisible({ timeout: 15_000 });
		await expect(rows(page)).toHaveCount(0);
	});

	test('is reached from the account menu, not the main nav', async ({ page }) => {
		await stub(page);
		await page.goto('/');
		await expect(page.locator('nav [data-journey="nav"][data-journey-key="inbox"]')).toHaveCount(0);
		await page.getByRole('button', { name: 'Account menu' }).click();
		await page.getByRole('menuitem', { name: 'Activity' }).click();
		await expect(page).toHaveURL(/\/activity$/);
		await expect(page.locator('main [data-pagehead] h1')).toHaveText('Activity');
	});
});
