import { devices, expect, test } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const { defaultBrowserType: _, ...phone } = devices['Pixel 7'];
test.use({ ...phone, viewport: { width: 390, height: 844 } });

const job = (id: string, over: object) => ({
	session_id: id,
	has_session: true,
	dispatched_at: '2026-12-26T08:00:00Z',
	progress: { pushed: false, posted: false, known: true },
	...over
});

const lost = [
	job('a', {
		name: 'Answer comments #7 widgets',
		end: 'out_of_memory',
		after_secs: 860,
		progress: { pushed: true, posted: true, known: true }
	}),
	job('b', {
		name: 'Review #12 a-rather-long-branch-name-that-has-to-wrap-somewhere',
		end: 'evicted',
		after_secs: 1900,
		detail: 'Evicted: The node was low on resource: memory.'
	}),
	job('c', { name: 'Nightly check', has_session: false, end: 'no_room', after_secs: 14400, rooms: ['memory'] })
];
const waiting = [{ session_id: 'd', name: 'Review #13 widgets', rooms: ['memory'], since: '2026-12-26T09:12:00Z' }];

test('lost jobs stand on top of the list on a phone, and one tap runs one again', async ({ page }) => {
	const errors = watch(page);
	await stubApi(page, [session(1), session(2)]);
	const asked: string[] = [];
	let left = lost;
	await page.route('**/api/v1/dispatch-records/**', async (route) => {
		const path = new URL(route.request().url()).pathname.replace('/api/v1/dispatch-records/', '');
		if (route.request().method() === 'POST') {
			asked.push(path);
			left = left.filter((j) => j.session_id !== path.split('/')[0]);
			return route.fulfill({ json: {} });
		}
		return route.fulfill({ json: path === 'worker-jobs' ? { needs_you: left, waiting } : [] });
	});
	await page.goto('/sessions?view=list');
	const cards = page.locator('[data-journey="lost-job"]');
	await expect(cards).toHaveCount(3);
	await expect(page.locator('[data-journey="waiting-job"]')).toContainText('memory');
	const first = await cards.first().boundingBox();
	const row = await page.locator('[data-journey="session"]').first().boundingBox();
	expect(first!.y).toBeLessThan(row!.y);
	expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
	for (const button of await cards.getByRole('button').all()) {
		expect((await button.boundingBox())!.height).toBeGreaterThanOrEqual(44);
	}
	if (process.env.LOST_JOBS_SHOT) await page.screenshot({ path: process.env.LOST_JOBS_SHOT });

	await cards.nth(1).getByRole('button', { name: 'Run it again' }).click();
	await expect(cards).toHaveCount(2);
	await cards.nth(1).getByRole('button', { name: 'Dismiss' }).click();
	await expect(cards).toHaveCount(1);
	expect(asked).toEqual(['b/redispatch', 'c/dismiss']);
	expect(errors).toEqual([]);
});
