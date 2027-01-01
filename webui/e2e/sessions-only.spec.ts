import { devices, expect, test } from '@playwright/test';
import { session, stubApi, watch } from './tiles.fixture';

const { defaultBrowserType: _, ...phone } = devices['Pixel 7'];
test.use({ ...phone, viewport: { width: 390, height: 844 } });

const job = (n: number, over: object = {}) => ({
	session_id: `job-${n}`,
	has_session: true,
	name: `Review #${n} a-rather-long-branch-name-that-has-to-be-cut`,
	end: 'out_of_memory',
	after_secs: 860,
	dispatched_at: new Date(Date.now() - n * 86_400_000).toISOString(),
	progress: { pushed: false, posted: false, known: true },
	...over
});
const jobs = [
	job(1),
	job(2, { name: 'Answer comments #7 widgets', progress: { pushed: true, posted: false, known: true } }),
	job(3, { end: 'evicted' }),
	job(4, { name: 'Nightly check', has_session: false, end: 'never_started', after_secs: null }),
	job(5)
];

/** The owner's decision: DESIGN.md, "The Sessions page shows sessions only". */
test('the Sessions page holds sessions only; stopped jobs wait in the bell', async ({ page }) => {
	const errors = watch(page);
	await stubApi(page, Array.from({ length: 12 }, (_, n) => session(n + 1)));
	const asked: string[] = [];
	let left = jobs;
	await page.route('**/api/v1/dispatch-records/**', async (route) => {
		const path = new URL(route.request().url()).pathname.replace('/api/v1/dispatch-records/', '');
		if (route.request().method() === 'POST') {
			asked.push(path);
			left = left.filter((j) => j.session_id !== path.split('/')[0]);
			return route.fulfill({ json: {} });
		}
		return route.fulfill({ json: path === 'worker-jobs' ? { needs_you: left, waiting: [] } : left });
	});
	const shot = async (name: string) => {
		if (!process.env.SHOTS) return;
		await page.waitForTimeout(700);
		await page.screenshot({ path: `${process.env.SHOTS}/${name}.png` });
	};
	await page.goto('/sessions?view=list');
	await expect(page.locator('[data-session-id]')).toHaveCount(12);
	const bell = page.locator('[data-tsu="NotificationCenter"] button').first();
	await expect(bell).toContainText('1');
	await shot('sessions');

	// Every piece of text in the list belongs to a session row or a group heading.
	const strangers = await page.locator('[data-journey="session-list"]').evaluate((list) => {
		const out: string[] = [];
		const texts = document.createTreeWalker(list, NodeFilter.SHOW_TEXT);
		while (texts.nextNode()) {
			const text = texts.currentNode.textContent?.trim();
			const el = texts.currentNode.parentElement;
			if (text && !el?.closest('[data-session-id], .ssh, style, script')) out.push(text);
		}
		return out;
	});
	expect(strangers).toEqual([]);
	const top = await page.locator('[data-journey="session-list"]').boundingBox();
	const row = await page.locator('[data-session-id]').first().boundingBox();
	expect(row!.y - top!.y, 'one heading above the first session').toBeLessThan(60);

	await bell.click();
	const entry = page.locator('[data-id="work-jobs"]');
	await expect(entry).toHaveCount(1);
	await expect(entry).toContainText('5 work jobs stopped');
	await shot('bell');
	await entry.getByRole('button', { name: 'Open' }).click();
	const rows = page.locator('[data-journey="lost-job"]');
	await expect(rows).toHaveCount(5);
	await expect(page.getByText('had already pushed')).toHaveCount(1);
	for (const box of await rows.all()) expect((await box.boundingBox())!.height).toBeLessThan(60);
	expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);

	const all = page.getByRole('checkbox', { name: 'All' });
	await expect(() => all.check({ force: true, timeout: 1000 })).toPass();
	for (const b of ['Run 5 again', 'Dismiss 5'])
		expect((await page.getByRole('button', { name: b }).boundingBox())!.height).toBeGreaterThanOrEqual(44);
	await shot('list');
	await page.getByRole('button', { name: 'Run 5 again' }).click();
	await expect(page.getByText('1 had already pushed or posted.')).toBeVisible();
	await shot('asks');
	await page.getByRole('button', { name: 'Cancel' }).click();
	expect(asked).toEqual([]);

	await page.getByRole('button', { name: 'Dismiss 5' }).click();
	await expect(rows).toHaveCount(0);
	await page.getByRole('button', { name: 'Undo' }).click();
	await expect(rows).toHaveCount(5);
	expect(asked).toEqual([]);
	await rows.nth(3).getByRole('checkbox').check({ force: true });
	await expect(page.locator('dialog[open]'), 'the question is closed').toHaveCount(1);
	await page.locator('.bar').getByRole('button', { name: 'Run again' }).click();
	await expect(rows).toHaveCount(4);
	expect(asked).toEqual(['job-4/redispatch']);
	expect(errors).toEqual([]);
});
