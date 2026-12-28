import { expect, test, type Page } from '@playwright/test';
import { session, stubApi, transcript } from './tiles.fixture';

const SHOTS = process.env.GUARD_SHOTS;
const NAME = 'Fix the import page';
const JOB = { ...session(3), name: NAME, last_message_text: 'Reading the import page' };
const STUCK = { step: 1, call: 'git push', times: 3 };
const SIZES = [
	['1200', { width: 1200, height: 900 }, false],
	['390', { width: 390, height: 844 }, true]
] as const;

const refusal = (step: number, call: string, calls: number, needs = call) => ({
	step,
	call,
	needs,
	calls,
	forbidden: needs === ''
});
const WATCHED = {
	binds: false,
	steps: [
		{ step: 1, title: 'Look around', allowed: 'git log, git status, Read', judged: 31, refused: 14 },
		{ step: 2, title: 'Implement', allowed: 'Edit, Write, cargo test', judged: 24, refused: 7 }
	],
	refused: [
		refusal(1, 'cat', 8),
		refusal(1, 'a shell command', 6, 'Bash'),
		refusal(2, 'sed', 4),
		refusal(2, 'curl', 2, ''),
		refusal(2, 'mcp__tracker__search', 1)
	]
};
const LONG = {
	binds: true,
	steps: Array.from({ length: 6 }, (_, i) => ({
		step: i + 1,
		title: `Part ${i + 1}`,
		allowed: 'git log',
		judged: 90,
		refused: 55
	})),
	refused: Array.from({ length: 60 }, (_, i) =>
		refusal(Math.floor(i / 10) + 1, `tool-${i}`, 10 - (i % 10), i % 10 === 4 ? '' : `tool-${i}`)
	)
};
const state = (over: object) => ({
	step: 2,
	title: 'Implement',
	allowed: 'Edit, Write, cargo test',
	disallowed: 'curl',
	transitions: [3],
	exit: true,
	tools: 'watches',
	...over
});

async function serve(page: Page, guard: object | null, over: object = {}) {
	const job = { ...JOB, ...over };
	const others = [1, 2, 4, 5].map((i) => ({ ...session(i), last_message_text: 'All tests pass' }));
	await stubApi(page, [others[0], job, ...others.slice(1)], { conversation: (id) => transcript(id, 3).slice(3) });
	await page.route(/\/sessions\/[^/]+\/guard$/, (r) => r.fulfill({ json: guard }));
}

const shot = async (page: Page, name: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, animations: 'disabled' });
};

for (const [width, viewport, hasTouch] of SIZES)
	test.describe(`${width} px`, () => {
		test.use({ viewport, hasTouch, colorScheme: 'dark' });

		const openList = async (page: Page, guard: object, over: object = {}) => {
			await serve(page, guard, over);
			await page.goto(`/sessions/${JOB.id}`);
			await page.locator('[data-journey="guard-refused"]').click();
			await expect(page.locator('[data-journey="guard-refusals"]')).toBeVisible();
		};

		test('what would be refused is chosen and copied per step', async ({ page }) => {
			await page.addInitScript(() => {
				Object.defineProperty(navigator, 'clipboard', {
					value: { writeText: async (text: string) => void Object.assign(window, { copied: text }) }
				});
			});
			await openList(page, state({ calls: WATCHED }));
			const list = page.getByRole('dialog', { name: 'Would be refused' });
			const rows = list.locator('[data-journey="guard-refusal"]');
			await expect(rows).toHaveCount(5);
			await expect(rows.nth(3).getByRole('checkbox')).toHaveCount(0);
			const copy = list.getByRole('button', { name: /^Copy/ });
			await expect(copy).toBeDisabled();
			await shot(page, `watching-${width}`);
			if (hasTouch)
				for (const row of await rows.all()) expect((await row.boundingBox())?.height).toBeGreaterThanOrEqual(43.9);
			// `hover` waits for the sliding sheet to come to rest, a forced click does not.
			await list.hover();
			await list.locator('.step').first().getByRole('checkbox').check({ force: true });
			await rows.nth(2).getByRole('checkbox').check({ force: true });
			await expect(copy).toHaveText('Copy 2 lines');
			await shot(page, `watching-chosen-${width}`);
			await copy.click();
			expect(await page.evaluate(() => (window as unknown as { copied: string }).copied)).toBe(
				'# Step 1: Look around\n[allowed]: git log, git status, Read, cat\n\n' +
					'# Step 2: Implement\n[allowed]: Edit, Write, cargo test, sed\n'
			);
			await page.keyboard.press('Escape');
			await expect(list).toHaveCount(0);
			await expect(page.locator('[data-journey="guard-refused"]')).toBeVisible();
			await shot(page, `chip-${width}`);
		});

		test('a long list scrolls under its one bar', async ({ page }) => {
			await openList(page, state({ tools: 'binds', calls: LONG }));
			const list = page.getByRole('dialog', { name: 'Refused' });
			await expect(list.locator('[data-journey="guard-refusal"]')).toHaveCount(60);
			await expect(list.getByRole('button', { name: /^Copy/ })).toBeInViewport();
			await shot(page, `long-${width}`);
			const last = list.locator('[data-journey="guard-refusal"]').last();
			await last.scrollIntoViewIfNeeded();
			await expect(last).toBeInViewport();
			await expect(list.getByRole('button', { name: /^Copy/ })).toBeInViewport();
			await shot(page, `long-end-${width}`);
			const over = await page.evaluate(() => (document.scrollingElement as Element).scrollWidth - innerWidth);
			expect(over).toBeLessThanOrEqual(0);
		});

		test('a word that opens the shell is taken by its own box only', async ({ page }) => {
			const steps = [{ step: 1, title: 'Look around', allowed: 'git log', judged: 40, refused: 23 }];
			const refused = [
				refusal(1, 'a shell command', 9, 'Bash'),
				refusal(1, 'python3', 7),
				refusal(1, 'cat', 5),
				refusal(1, 'curl', 2, '')
			];
			await openList(page, state({ step: 1, title: 'Look around', calls: { binds: false, steps, refused } }));
			const list = page.getByRole('dialog', { name: 'Would be refused' });
			const rows = list.locator('[data-journey="guard-refusal"]');
			await expect(rows.last()).toContainText('allows every command');
			await expect(rows.first()).toContainText('can run anything');
			await list.hover();
			await list.locator('.step').getByRole('checkbox').check({ force: true });
			await expect(list.locator('[data-journey="guard-refusal"] input:checked')).toHaveCount(1);
			await expect(rows.nth(1).getByRole('checkbox')).toBeChecked();
			await shot(page, `wide-${width}`);
		});

		test('a card says what the guard stops', async ({ page }) => {
			await serve(page, null, { guard_stuck: STUCK });
			await page.goto('/sessions?view=grid');
			await page.locator('[data-journey="session"]').first().waitFor();
			await expect(page.locator('[data-journey="guard-stuck"]')).toHaveText('guard refused git push, 3 times');
			await shot(page, `cards-${width}`);
		});

		test('an ended session keeps its list', async ({ page }) => {
			const ended = { ended_at: new Date().toISOString(), end_reason: 'completed', status: 'inactive' };
			const kept = { step: -1, title: '', allowed: '', disallowed: '', transitions: [], exit: false };
			await openList(page, { ...kept, calls: { ...WATCHED, binds: true } }, ended);
			await expect(page.getByRole('dialog', { name: 'Refused' })).toBeVisible();
			await shot(page, `ended-list-${width}`);
			await page.keyboard.press('Escape');
			await expect(page.locator('[data-journey="head-guard"]')).toContainText(hasTouch ? 'exited 21' : '21 refused');
			await shot(page, `ended-${width}`);
		});

		test('a job stopped by the guard says so on its row and in its header', async ({ page }) => {
			const calls = { ...WATCHED, binds: true, again: STUCK };
			await serve(page, state({ step: 1, tools: 'binds', calls }), { guard_stuck: STUCK });
			await page.goto('/sessions');
			const rows = page.locator('[data-journey="session"]');
			const told = rows.locator('[data-journey="guard-stuck"]');
			await expect(told).toHaveText('guard refused git push, 3 times');
			expect(await told.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(0);
			await expect(told).toBeVisible();
			await shot(page, `row-stuck-${width}`);
			await rows.filter({ hasText: NAME }).locator('[data-journey="title"]').click();
			await expect(page.locator('[data-journey="header"] [data-journey="guard-stuck"]')).toBeVisible();
			await shot(page, `header-stuck-${width}`);
		});

		test('nothing refused shows nothing new', async ({ page }) => {
			await serve(page, state({ calls: { ...WATCHED, steps: [], refused: [] } }));
			await page.goto('/sessions');
			await page.locator('[data-journey="session"]').first().waitFor();
			await expect(page.locator('[data-journey="guard-stuck"]')).toHaveCount(0);
			await shot(page, `row-plain-${width}`);
			await page.goto(`/sessions/${JOB.id}`);
			await expect(page.locator('[data-journey="head-guard"]')).toContainText(hasTouch ? '2' : 'watched');
			await shot(page, `header-plain-${width}`);
			const chip = page.locator('[data-journey="guard-refused"]');
			await expect(chip).toHaveCount(hasTouch ? 1 : 0);
			if (!hasTouch) return;
			const fits = await chip.evaluate((el) => {
				const box = el.getBoundingClientRect();
				const line = (el.closest('[data-journey="head-meta"]') as Element).getBoundingClientRect();
				const x = box.x + box.width / 2;
				const hit = [box.y - 3, box.bottom + 14].every((y) => el.contains(document.elementFromPoint(x, y)));
				return { inside: box.right <= line.right && box.left >= line.left, low: box.height <= 28, hit };
			});
			expect(fits).toEqual({ inside: true, low: true, hit: true });
			await chip.click();
			const sheet = page.getByRole('dialog', { name: 'Guard' });
			await expect(sheet).toContainText('Step 2 · Implement');
			await expect(sheet).toContainText('Nothing refused so far');
			await expect(sheet.getByRole('button', { name: /^Copy/ })).toHaveCount(0);
			await shot(page, `sheet-plain-${width}`);
			const asked = page.waitForRequest(/\/guard\/transition$/);
			await sheet.getByRole('combobox').selectOption('exit');
			await sheet.getByRole('button', { name: 'Request transition' }).click();
			expect((await asked).postDataJSON()).toEqual({ step: 'exit' });
		});
	});
