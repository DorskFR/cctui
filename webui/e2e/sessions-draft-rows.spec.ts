import { type Page, expect, test } from '@playwright/test';
import { resize, session, stubApi, watch } from './tiles.fixture';

const TITLE = 'nightly rollout';

const ACCOUNT = {
	id: 'acc-1',
	name: 'pumpkin',
	emoji: null,
	user_id: 'u1',
	user_name: 'dorsk',
	created_at: '2026-01-01T00:00:00Z',
	updated_at: '2026-01-01T00:00:00Z',
	providers: [],
	pool_eligible: false,
	pool_weight: 1,
	env_names: []
};

function done(i: number, account: string | null) {
	return {
		...session(i),
		bucket: 'done',
		name: TITLE,
		model: 'claude-opus-5-5',
		effort: 'high',
		account_name: account,
		last_message_text: 'All checks pass.',
		last_message_at: new Date(Date.now() - i * 60_000).toISOString()
	};
}

function draft(i: number, account: string | null, name = TITLE) {
	return {
		...session(i),
		status: 'draft',
		liveness: 'offline',
		bucket: 'done',
		name,
		model: null,
		effort: null,
		account_name: null,
		last_message_text: null,
		last_message_at: null,
		metadata: {
			draft_saved_at: new Date(Date.now() - 3 * 60_000).toISOString(),
			draft: { prompt: `stage the rollout ${i}`, model: 'opus', effort: 'high', account }
		}
	};
}

function list(withAccount: boolean, name = TITLE) {
	const acc = withAccount ? ACCOUNT.name : null;
	const id = withAccount ? ACCOUNT.id : null;
	return [done(2, acc), done(5, acc), done(8, acc), draft(10, id, name), draft(11, id, name), draft(12, id, name)];
}

async function open(page: Page, density: 'compact' | 'normal', withAccount: boolean, width = 1280, name = TITLE) {
	await stubApi(page, list(withAccount, name), { settings: { sessionList: { density } } });
	await page.route('**/api/v1/accounts', (route) => route.fulfill({ json: [ACCOUNT] }));
	await page.addInitScript(() => localStorage.setItem('cctui_list_section', 'live,drafts'));
	await page.setViewportSize({ width, height: 900 });
	await page.goto('/sessions?view=list');
	await expect(page.locator('[data-journey-key="drafts"] [data-journey="session"]')).toHaveCount(3);
	await expect(page.locator('[data-journey-key="done"] [data-journey="session"]')).toHaveCount(3);
}

const measure = (page: Page) =>
	page.evaluate(() => {
		const rows = (key: string) =>
			[...document.querySelectorAll<HTMLElement>(`[data-journey-key="${key}"] [data-journey="session"]`)];
		const box = (el: Element | null | undefined) => {
			const b = el?.getBoundingClientRect();
			return b ? { x: b.x, y: b.y, w: b.width, h: b.height, bottom: b.bottom } : null;
		};
		const drafts = rows('drafts');
		const dones = rows('done');
		const px = (v: string) => parseFloat(v) || 0;
		const hit = (btn: HTMLElement) => {
			const b = btn.getBoundingClientRect();
			const cx = b.x + b.width / 2;
			const cy = b.y + b.height / 2;
			const at = (y: number) => document.elementFromPoint(cx, y)?.closest('button') === btn;
			return at(cy - 11.5) && at(cy + 11.5);
		};
		return {
			frames: new Set(drafts.map((r) => r.closest('[data-testid="row-frame"]'))).size,
			framed: drafts.every((r) => !!r.closest('[data-testid="row-frame"]')),
			topRadius: px(getComputedStyle(drafts[0]).borderTopLeftRadius),
			bottomRadius: px(getComputedStyle(drafts[drafts.length - 1]).borderBottomLeftRadius),
			gaps: drafts.slice(1).map((r, i) => r.getBoundingClientRect().top - drafts[i].getBoundingClientRect().bottom),
			draft: drafts.map(box),
			done: dones.map(box),
			draftMachine: drafts.map((r) => box(r.querySelector('.machine'))?.x ?? null),
			doneMachine: dones.map((r) => box(r.querySelector('.machine'))?.x ?? null),
			draftAccount: drafts.map((r) => (r.querySelector('.who .slot')?.childElementCount ?? 0) > 0),
			draftTime: drafts.map((r) => r.querySelector('.time')?.textContent?.trim() ?? ''),
			draftTimeTitle: drafts.map((r) => r.querySelector('.time')?.getAttribute('title') ?? ''),
			draftPreview: drafts.map((r) => r.querySelector('.preview')?.textContent?.trim() ?? ''),
			draftModel: drafts.map((r) => r.querySelector('.model')?.textContent?.trim() ?? null),
			hits: drafts.flatMap((r) => [...r.querySelectorAll<HTMLElement>('.draft-actions button')].map(hit)),
			draftsDot: !!document.querySelector('[data-journey-key="drafts"] .sh-lead > *'),
			draftsLabel: box(document.querySelector('[data-journey-key="drafts"] .sh-title'))?.x ?? null,
			doneLabel: box(document.querySelector('[data-journey-key="done"] .sh-title'))?.x ?? null
		};
	});

async function expectLikeSessionRows(page: Page, withAccount: boolean) {
	const r = await measure(page);
	const dump = JSON.stringify(r);

	expect(r.framed, dump).toBe(true);
	expect(r.frames, dump).toBe(1);
	expect(r.topRadius, dump).toBeGreaterThan(0);
	expect(r.bottomRadius, dump).toBeGreaterThan(0);
	for (const g of r.gaps) expect(Math.abs(g), dump).toBeLessThanOrEqual(0.5);

	const ref = r.done[0]!;
	for (const d of r.draft) {
		expect(Math.abs(d!.x - ref.x), dump).toBeLessThanOrEqual(0.5);
		expect(Math.abs(d!.w - ref.w), dump).toBeLessThanOrEqual(0.5);
		expect(Math.abs(d!.h - ref.h), dump).toBeLessThanOrEqual(0.5);
	}

	for (const x of r.draftMachine) expect(Math.abs(x! - r.doneMachine[0]!), dump).toBeLessThanOrEqual(0.5);
	for (const a of r.draftAccount) expect(a, dump).toBe(withAccount);
	for (const t of r.draftTime) expect(t, dump).toMatch(/^\d+\s?m/);
	for (const t of r.draftTimeTitle) expect(t, dump).toMatch(/^autosaved /);
	for (const [i, p] of r.draftPreview.entries()) expect(p, dump).toBe(`stage the rollout ${10 + i}`);
	for (const mdl of r.draftModel) expect(mdl, dump).toBe('opus · high');
	expect(r.hits.length, dump).toBe(9);
	for (const h of r.hits) expect(h, dump).toBe(true);

	expect(r.draftsDot, dump).toBe(true);
	expect(r.draftsLabel, dump).not.toBeNull();
	expect(Math.abs(r.draftsLabel! - r.doneLabel!), dump).toBeLessThanOrEqual(0.5);
}

const actionLayout = (page: Page) =>
	page.evaluate(() => {
		const rows = [...document.querySelectorAll<HTMLElement>('[data-journey-key="drafts"] [data-journey="session"]')];
		return rows.map((row) => {
			const r = row.getBoundingClientRect();
			const group = row.querySelector<HTMLElement>('[data-tsu="ButtonGroup"]')!.getBoundingClientRect();
			const right = (sel: string) => row.querySelector(sel)?.getBoundingClientRect().right ?? null;
			return {
				row: { left: r.left, right: r.right, top: r.top, bottom: r.bottom },
				group: { left: group.left, right: group.right },
				model: right('.model'),
				time: right('.time'),
				buttons: [...row.querySelectorAll<HTMLElement>('[data-tsu="ButtonGroup"] > button')].map((b) => {
					const x = b.getBoundingClientRect();
					return {
						name: b.getAttribute('aria-label') ?? b.textContent?.trim() ?? '',
						left: x.left,
						right: x.right,
						top: x.top,
						bottom: x.bottom
					};
				})
			};
		});
	});

for (const density of ['compact', 'normal'] as const) {
	test(`${density} draft rows match session rows without an account`, async ({ page }) => {
		const errors = watch(page);
		await open(page, density, false);
		await expectLikeSessionRows(page, false);
		expect(errors).toEqual([]);
	});

	test(`${density} draft rows match session rows with an account, at every width`, async ({ page }) => {
		const errors = watch(page);
		await open(page, density, true);
		await test.step('match session rows', () => expectLikeSessionRows(page, true));

		await test.step('actions line up in one right-aligned column after the model and the age at 1280px', async () => {
			const rows = await actionLayout(page);
			const dump = JSON.stringify(rows);
			expect(rows.length, dump).toBe(3);
			for (const r of rows) {
				expect(Math.abs(r.group.right - rows[0].group.right), dump).toBeLessThanOrEqual(1);
				expect(r.model, dump).not.toBeNull();
				expect(r.group.left, dump).toBeGreaterThanOrEqual(r.model!);
				expect(r.group.left, dump).toBeGreaterThanOrEqual(r.time!);
				expect(r.buttons.map((b) => b.name), dump).toEqual(['Launch', 'Edit', 'Discard']);
			}
			await page.screenshot({ path: test.info().outputPath(`draft-rows-${density}-1280.png`) });
		});

		for (const width of [412, 360]) {
			await test.step(`keep session row height and 24px hit targets at ${width}px`, async () => {
				await resize(page, { width, height: 900 });
				const r = await measure(page);
				const dump = JSON.stringify(r);

				expect(r.framed, dump).toBe(true);
				for (const d of r.draft) expect(Math.abs(d!.h - r.done[0]!.h), dump).toBeLessThanOrEqual(0.5);
				for (const h of r.hits) expect(h, dump).toBe(true);
			});
		}

		await test.step('fit 390px with icon-only actions inside the row', async () => {
			await resize(page, { width: 390, height: 900 });
			const overflow = await page.evaluate(() => document.scrollingElement!.scrollWidth - window.innerWidth);
			expect(overflow).toBeLessThanOrEqual(0);
			const rows = await actionLayout(page);
			const dump = JSON.stringify(rows);
			for (const r of rows) {
				expect(r.buttons.map((b) => b.name), dump).toEqual(['Launch', 'Edit', 'Discard']);
				for (const b of r.buttons) {
					expect(b.left, dump).toBeGreaterThanOrEqual(r.row.left);
					expect(b.right, dump).toBeLessThanOrEqual(r.row.right);
					expect(b.top, dump).toBeGreaterThanOrEqual(r.row.top);
					expect(b.bottom, dump).toBeLessThanOrEqual(r.row.bottom);
				}
			}
			const launch = page.locator('[data-journey-key="drafts"]').getByRole('button', { name: 'Launch' }).first();
			await expect(launch.locator('[data-label]')).toBeHidden();
			await page.screenshot({ path: test.info().outputPath(`draft-rows-${density}-390.png`) });
		});
		expect(errors).toEqual([]);
	});
}

const LONG_TITLE = 'stage the nightly rollout across every region and verify the canary dashboards before promoting it';

const overlaps = (page: Page) =>
	page.evaluate(() => {
		type Box = { left: number; right: number; top: number; bottom: number };
		const rect = (el: Element): Box => {
			const r = el.getBoundingClientRect();
			return { left: r.left, right: r.right, top: r.top, bottom: r.bottom };
		};
		const cut = (a: Box, b: Box): Box => ({
			left: Math.max(a.left, b.left),
			right: Math.min(a.right, b.right),
			top: Math.max(a.top, b.top),
			bottom: Math.min(a.bottom, b.bottom)
		});
		const meets = (a: Box, b: Box) => {
			const c = cut(a, b);
			return c.right - c.left > 0.5 && c.bottom - c.top > 0.5;
		};
		const rows = [...document.querySelectorAll<HTMLElement>('[data-journey-key="drafts"] [data-journey="session"]')];
		return rows.map((row) => {
			const group = rect(row.querySelector('[data-journey="draft-actions"]')!);
			const body = rect(row.querySelector('.body')!);
			const title = rect(row.querySelector('[data-journey="title"]')!);
			const text = [...row.querySelectorAll<HTMLElement>('.title, .preview, .time, .model, .cwd, .machine, .tokens')]
				.filter((el) => el.getClientRects().length > 0 && getComputedStyle(el).visibility !== 'hidden')
				.map((el) => ({ cls: el.className, shown: cut(rect(el), body) }))
				.filter((t) => t.shown.right - t.shown.left > 0.5);
			return {
				group,
				title,
				titleHit: meets(title, group),
				textHits: text.filter((t) => meets(t.shown, group)).map((t) => t.cls)
			};
		});
	});

for (const density of ['compact', 'normal'] as const) {
	test(`${density} draft actions never overlap the row text`, async ({ page }) => {
		const errors = watch(page);
		await open(page, density, true, 1280, LONG_TITLE);
		for (const width of [1280, 768, 412, 360]) {
			await test.step(`at ${width}px`, async () => {
				await resize(page, { width, height: 900 });
				const rows = await overlaps(page);
				const dump = JSON.stringify(rows);
				expect(rows.length, dump).toBe(3);
				for (const r of rows) {
					expect(r.titleHit, dump).toBe(false);
					expect(r.title.right, dump).toBeLessThanOrEqual(r.group.left);
					expect(r.textHits, dump).toEqual([]);
				}
				await page.screenshot({ path: test.info().outputPath(`draft-rows-${density}-${width}-long.png`) });
			});
		}
		expect(errors).toEqual([]);
	});
}

test('clicking a draft row body opens the spawner prefilled with that draft', async ({ page }) => {
	const errors = watch(page);
	await open(page, 'normal', true, 1280);
	const row = page.locator('[data-journey-key="drafts"] [data-journey="session"]').nth(1);
	await row.locator('.title').click();
	const dialog = page.locator('dialog[open]').first();
	await expect(dialog.locator('[data-journey="spawn"]')).toBeVisible();
	await expect(dialog.locator('[data-journey="prompt"] textarea, textarea[data-journey="prompt"]').first()).toHaveValue(
		'stage the rollout 11'
	);
	expect(errors).toEqual([]);
});
