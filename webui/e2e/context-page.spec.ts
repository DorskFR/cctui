import { expect, test, type Page } from '@playwright/test';
import { stubApi } from './tiles.fixture';

type Body = Record<string, unknown>;
type Match = { machines: string[]; groups?: string[]; paths: string[]; labels: string[]; adapters: string[]; reach?: string };
type Item = Body & { id: string; name: string; kind: string; body: string; version: number; match: Match };
type Call = { method: string; path: string; body: Body | null };

const ME = 'u-alice';
const SHOTS = process.env.CONTEXT_SHOTS;
const T0 = Date.parse('2026-11-20T00:00:00Z');
const at = (days: number) => new Date(T0 - days * 86_400_000).toISOString();

const machine = (id: string, user_id: string, online = true) => ({
	id,
	user_id,
	name: id,
	display_name: null,
	first_seen_at: at(90),
	last_seen_at: at(0),
	revoked_at: null,
	kind: 'persistent',
	hue: null,
	key_preview: null,
	liveness: online ? 'online' : 'offline'
});
const MACHINES = [
	machine('box-a', ME),
	machine('box-b', ME, false),
	machine('worker-1', ME),
	machine('worker-2', ME),
	machine('bob-desktop', 'u-bob'),
	machine('bob-laptop', 'u-bob', false),
	machine('carol-workstation-with-a-rather-long-hostname', 'u-carol')
];
const USERS = [
	{ id: ME, name: 'alice' },
	{ id: 'u-bob', name: 'bob' },
	{ id: 'u-carol', name: 'carol' }
];

const match = (over: Partial<Match> = {}): Match => ({ machines: [], groups: [], paths: [], labels: [], adapters: [], ...over });
let seq = 0;
function entry(name: string, title: string, kind: string, over: Partial<Item> = {}): Item {
	seq++;
	const version = (over.version as number) ?? 1 + (seq % 4);
	return {
		id: `item-${seq}`,
		user_id: ME,
		kind,
		name,
		title,
		body: `${title}.\nKeep it short and verifiable.`,
		scope: 'user',
		scope_ref: null,
		match: match(),
		tags: [],
		enabled: true,
		version,
		pending: null,
		created_by_session: null,
		updated_by_session: seq % 5 === 0 ? `5e55${seq}000-0000-4000-8000-000000000000` : null,
		created_at: at(60),
		updated_at: at(seq % 30),
		...over
	};
}

function fixture(): Item[] {
	seq = 0;
	const rows: Item[] = [
		entry('cli-tools', 'CLI tools', 'rule', {
			body: 'for issues use `yt`\nfor chat use `scli`\nfor code hosting use `gh`',
			version: 3
		}),
		entry('background-first', 'Background first', 'rule'),
		entry('code-comments', 'Code comments: only when forced', 'rule', { match: match({ reach: 'all_users' }) }),
		entry('verify-everything', "Don't trust: verify", 'rule', { match: match({ reach: 'all_users' }) }),
		entry('finish-the-work', 'Finish the work end to end', 'rule', { match: match({ groups: ['g-personal'] }) }),
		entry('worker-bake-checklist', 'Worker bake checklist', 'memory', {
			match: match({ groups: ['g-workers'], machines: ['box-a'] })
		}),
		entry('release-pipeline', 'Release pipeline notes', 'memory', {
			match: match({ machines: ['box-a'], paths: ['/home/alice/widgets'] })
		}),
		entry('test-budget', 'Test suites: ten-minute budget', 'rule', { match: match({ groups: ['g-workers'] }) }),
		entry('no-worktrees', 'No worktrees', 'rule', { match: match({ groups: ['g-workers', 'g-personal'] }) }),
		entry('codex-sandbox-flags', 'Codex sandbox flags', 'memory', { match: match({ adapters: ['codex'] }) }),
		entry('team-onboarding', 'Team onboarding notes', 'memory', {
			match: match({ reach: 'all_users', machines: ['bob-desktop'] })
		}),
		entry('printer-quirks', 'Printer quirks', 'memory', { enabled: false, match: match({ machines: ['box-b'] }) }),
		entry('weekly-report', 'Weekly report', 'prompt', { body: 'Summarise the week for {{topic}} from {{cwd}}.' }),
		entry('triage-inbox', 'Triage the inbox', 'prompt'),
		entry(
			'a-very-long-slug-that-keeps-going-well-past-any-column-width-you-would-expect',
			'And a title that is also far too long to fit in the column it is given at any reasonable width',
			'memory'
		)
	];
	rows[1].pending = { ...rows[1], body: `${rows[1].body}\nPropose: also mention the exit code.` };
	rows[1].updated_by_session = 'feedbeef-0000-4000-8000-000000000000';
	for (let i = 0; i < 14; i++) rows.push(entry(`house-note-${String(i).padStart(2, '0')}`, `House note ${i}`, i % 3 ? 'memory' : 'rule'));
	return rows;
}

async function stub(page: Page) {
	const calls: Call[] = [];
	const items = fixture();
	const groups = [
		{ id: 'g-personal', user_id: ME, name: 'Personal boxes', machine_ids: ['box-a', 'box-b'], created_at: at(30), updated_at: at(30) },
		{ id: 'g-workers', user_id: ME, name: 'Workers', machine_ids: ['worker-1', 'worker-2'], created_at: at(30), updated_at: at(30) }
	];
	const history = new Map<string, Body[]>();
	const revisionsOf = (it: Item) =>
		history.get(it.id) ??
		Array.from({ length: it.version }, (_, i) => ({
			version: it.version - i,
			spec: { ...it, body: i === 0 ? it.body : `${it.body.split('\n')[0]}\nearlier wording ${it.version - i}` },
			by_session: i === 1 ? 'abcd1234-0000-4000-8000-000000000000' : null,
			created_at: at(i * 7)
		}));

	await stubApi(page, []);
	await page.unroute('**/api/v1/ws**');
	await page.routeWebSocket('**/api/v1/ws', (ws) => ws.close());
	await page.route('**/api/v1/**', async (route) => {
		const req = route.request();
		const path = new URL(req.url()).pathname.replace('/api/v1', '');
		const method = req.method();
		const body = method === 'GET' ? null : ((req.postDataJSON() ?? null) as Body | null);
		const json = (b: unknown, status = 200) => route.fulfill({ status, json: b });
		if (path === '/me') return json({ role: 'admin', user_id: ME, user_name: 'alice', machine_id: null, scopes: [], token_preview: 'x' });
		if (path === '/admin/users') return json(USERS.map((u) => ({ ...u, revoked_at: null })));
		const own = /^\/admin\/users\/([^/]+)\/machines$/.exec(path);
		if (own) return json(MACHINES.filter((x) => x.user_id === own[1]));
		if (path === '/machines/resources')
			return json(
				MACHINES.map((x) => ({
					machine_id: x.id,
					name: x.name,
					display_name: null,
					hue: null,
					liveness: x.liveness,
					connected: x.liveness === 'online',
					last_seen_at: at(0),
					resources: null,
					updated_at: null
				}))
			);
		if (!path.startsWith('/context')) return route.fallback();
		if (method !== 'GET') calls.push({ method, path, body });
		if (path === '/context' && method === 'GET') return json(items);
		if (path === '/context' && method === 'PATCH') {
			const req = body as { ids: string[]; set?: { clear_machines?: boolean } };
			const hit = items.filter((i) => req.ids.includes(i.id));
			for (const it of hit) if (req.set?.clear_machines) it.match = { ...it.match, machines: [], groups: [] };
			return json({ outcomes: hit.map((item) => ({ id: item.id, item })) });
		}
		if (path === '/context/groups') {
			if (method === 'GET') return json(groups);
			const g = { id: `g-${groups.length + 1}`, user_id: ME, created_at: at(0), updated_at: at(0), ...(body as Body) };
			groups.push(g as (typeof groups)[number]);
			return json(g, 201);
		}
		const grp = /^\/context\/groups\/([^/]+)$/.exec(path);
		if (grp) {
			const g = groups.find((x) => x.id === grp[1])!;
			if (method === 'DELETE') return json(null, 204);
			Object.assign(g, body);
			return json(g);
		}
		const revs = /^\/context\/([^/]+)\/revisions$/.exec(path);
		if (revs) return json(revisionsOf(items.find((i) => i.id === revs[1])!));
		const one = /^\/context\/([^/]+)$/.exec(path);
		if (one && method === 'PATCH') {
			const it = items.find((i) => i.id === one[1])!;
			const before = revisionsOf(it);
			Object.assign(it, (body as { spec: Body }).spec, { version: it.version + 1, updated_at: at(0), updated_by_session: null });
			history.set(it.id, [{ version: it.version, spec: { ...it }, by_session: null, created_at: at(0) }, ...before]);
			return json(it);
		}
		return json(items[0]);
	});
	return { calls, items };
}

const row = (page: Page, slug: string) => page.locator(`[data-row="${slug}"]`);

test('the context page lists, filters by target, edits, restores and groups', async ({ page }) => {
	await page.setViewportSize({ width: 1600, height: 900 });
	const { calls } = await stub(page);
	await page.goto('/context');

	const first = row(page, 'cli-tools');
	await expect(first).toBeVisible();
	const slug = first.locator('[data-slug]');
	const title = first.locator('[data-title]');
	await expect(slug).toHaveText('cli-tools');
	await expect(title).toHaveText('CLI tools');
	const [sx, tx] = await Promise.all([slug.boundingBox(), title.boundingBox()]);
	expect(sx!.x).toBeLessThan(tx!.x);

	await page.locator('[data-context-rail] [data-target="worker-1"]').click();
	await expect(page.locator('[data-band]')).toContainText('worker-1');
	await expect(row(page, 'release-pipeline')).toHaveCount(0);
	await expect(row(page, 'test-budget').locator('[data-why]')).toHaveText('Workers');
	await expect(row(page, 'cli-tools').locator('[data-why]')).toHaveText('My machines');
	await page.locator('[data-context-rail] [data-target="all"]').click();

	await page.getByRole('radio', { name: 'Matrix' }).click();
	const matrix = page.locator('[data-context-matrix]');
	await expect(matrix).toBeVisible();
	await expect(matrix.locator('[data-cell="worker-bake-checklist|box-a"] .k.d')).toHaveCount(1);
	await expect(matrix.locator('[data-cell="worker-bake-checklist|worker-1"] .k.g')).toHaveCount(1);
	await page.getByRole('radio', { name: 'List' }).click();

	await row(page, 'cli-tools').click();
	const detail = page.locator('[data-detail]');
	await expect(detail.locator('[data-detail-slug]')).toHaveText('cli-tools');
	const body = detail.getByRole('textbox', { name: 'Body' });
	await body.fill('for issues use `yt`\nfor code hosting use `gh`');
	await page.getByRole('region', { name: 'Unsaved changes' }).getByRole('button', { name: 'Save' }).click();
	await expect.poll(() => calls.filter((c) => c.method === 'PATCH').length).toBe(1);
	expect(calls.at(-1)).toMatchObject({ path: '/context/item-1', body: { spec: { body: 'for issues use `yt`\nfor code hosting use `gh`', kind: 'rule' } } });
	expect((calls.at(-1)!.body as { spec: { match: Body } }).spec.match).not.toHaveProperty('group_machines');
	await expect(page.getByRole('region', { name: 'Unsaved changes' })).toHaveCount(0);

	await detail.getByRole('tab', { name: /Revisions/ }).click();
	await expect(detail.locator('[data-rev="4"]')).toContainText('current');
	await detail.locator('[data-rev="1"]').click();
	await detail.getByRole('button', { name: 'Restore v1' }).click();
	await expect.poll(() => calls.filter((c) => c.method === 'PATCH').length).toBe(2);
	expect(calls.at(-1)).toMatchObject({ path: '/context/item-1', body: { spec: { body: 'for issues use `yt`\nearlier wording 1' } } });
	await expect(detail.locator('[data-rev="5"]')).toContainText('current');

	await page.keyboard.press('Escape');
	await expect(detail).toHaveCount(0);

	await page.locator('[data-context-rail]').getByRole('button', { name: '+ New' }).first().click();
	const name = page.getByRole('textbox', { name: 'Group name' });
	await name.fill('Build farm');
	await name.press('Enter');
	await expect.poll(() => calls.find((c) => c.path === '/context/groups')?.body).toEqual({ name: 'Build farm', machine_ids: [] });
	await expect(page.locator('[data-band]')).toContainText('Build farm');
	await page.locator('[data-band]').getByRole('button', { name: 'worker-2' }).click();
	await expect
		.poll(() => calls.find((c) => c.method === 'PATCH' && c.path === '/context/groups/g-3')?.body)
		.toEqual({ name: 'Build farm', machine_ids: ['worker-2'] });
});

test('the old settings review link opens the entry on its revisions', async ({ page }) => {
	await stub(page);
	await page.goto('/settings/privacy?review=item-2');
	await expect(page).toHaveURL(/\/context\?review=item-2$/);
	const detail = page.locator('[data-detail]');
	await expect(detail.locator('[data-detail-slug]')).toHaveText('background-first');
	await expect(detail.locator('[data-rev="pending"]')).toContainText('awaiting approval');
	await expect(detail.getByRole('button', { name: 'Approve' })).toBeVisible();
});

test('checked rows are enforced together from the header', async ({ page }) => {
	await page.setViewportSize({ width: 1600, height: 900 });
	const { calls, items } = await stub(page);
	await page.goto('/context');
	await row(page, 'house-note-01').getByRole('checkbox').check({ force: true });
	await row(page, 'house-note-02').getByRole('checkbox').check({ force: true });
	const bulk = page.locator('[data-bulk]');
	await expect(bulk).toContainText('2 selected');
	await bulk.getByRole('button', { name: 'Enforce', exact: true }).click();
	await expect.poll(() => calls.filter((c) => c.method === 'PATCH').length).toBe(1);
	expect(calls).toEqual([
		{
			method: 'PATCH',
			path: '/context',
			body: { ids: ['house-note-01', 'house-note-02'].map((n) => items.find((i) => i.name === n)!.id), kind: 'rule' }
		}
	]);
	await bulk.getByRole('button', { name: 'Clear selection' }).click();
	await expect(bulk).toHaveCount(0);
});

test('checked rows have their targets cleared from the header', async ({ page }) => {
	await page.setViewportSize({ width: 1600, height: 900 });
	const { calls, items } = await stub(page);
	await page.goto('/context');
	await row(page, 'worker-bake-checklist').getByRole('checkbox').check({ force: true });
	await row(page, 'release-pipeline').getByRole('checkbox').check({ force: true });
	await page.locator('[data-bulk]').getByRole('button', { name: 'Clear targets' }).click();
	const dialog = page.getByRole('dialog');
	await expect(dialog).toContainText('Clear the targets of 2 entries?');
	await dialog.getByRole('button', { name: 'Clear targets' }).click();
	await expect.poll(() => calls.find((c) => c.method === 'PATCH' && c.path === '/context')?.body).toEqual({
		ids: ['worker-bake-checklist', 'release-pipeline'].map((n) => items.find((i) => i.name === n)!.id),
		set: { clear_machines: true }
	});
	await expect(row(page, 'worker-bake-checklist')).not.toContainText('Workers');
	await expect(row(page, 'release-pipeline')).not.toContainText('box-a');
	await expect(row(page, 'release-pipeline')).toContainText('My machines');
});

test('no text spills out of its box', async ({ page }) => {
	for (const size of [
		{ width: 1600, height: 900 },
		{ width: 1100, height: 800 },
		{ width: 390, height: 800 }
	]) {
		await page.setViewportSize(size);
		await stub(page);
		await page.goto('/context');
		await expect(row(page, 'cli-tools')).toBeVisible();
		if (size.width > 1024) {
			await row(page, 'cli-tools').click();
			await expect(page.locator('[data-detail]')).toBeVisible();
		}
		const spills = await page.evaluate(() => {
			const out: string[] = [];
			const root = document.querySelector('[data-journey="context"]')!;
			const box = root.getBoundingClientRect();
			const scrolls = (el: Element) => {
				for (let p = el.parentElement; p && p !== root; p = p.parentElement)
					if (['auto', 'scroll'].includes(getComputedStyle(p).overflowX)) return true;
				return false;
			};
			for (const el of root.querySelectorAll<HTMLElement>('[data-slug], [data-title], [data-pills], th, .nm, [data-band]')) {
				const r = el.getBoundingClientRect();
				if (!r.width) continue;
				const cell = el.parentElement?.closest('td, th, button, [data-band]');
				const edge = cell ? cell.getBoundingClientRect().right : box.right;
				if (r.right > edge + 1 || (!scrolls(el) && r.right > box.right + 1))
					out.push(`${el.className}: ${el.textContent?.slice(0, 30)}`);
			}
			if (document.documentElement.scrollWidth > window.innerWidth + 1) out.push('page scrolls sideways');
			if (window.innerWidth > 1024 && document.documentElement.scrollHeight > window.innerHeight + 1)
				out.push(`page scrolls down: ${document.documentElement.scrollHeight} > ${window.innerHeight}`);
			return out;
		});
		expect(spills, `${size.width}px`).toEqual([]);
	}
});

test.describe('screenshots', () => {
	test.skip(!SHOTS, 'set CONTEXT_SHOTS to a directory to write the review screenshots');

	test('desktop and phone', async ({ page }) => {
		const shot = (name: string) => page.screenshot({ path: `${SHOTS}/${name}.png` });
		await page.setViewportSize({ width: 1600, height: 900 });
		await stub(page);
		await page.goto('/context');
		await expect(row(page, 'cli-tools')).toBeVisible();
		await shot('desktop-list');
		await page.locator('[data-context-rail] [data-target="worker-1"]').click();
		await row(page, 'test-budget').click();
		await shot('desktop-machine');
		await page.keyboard.press('Escape');
		await page.locator('[data-context-rail] [data-target="all"]').click();
		await page.getByRole('radio', { name: 'Matrix' }).click();
		await shot('desktop-matrix');
		await page.getByRole('radio', { name: 'List' }).click();
		await row(page, 'background-first').click();
		await page.locator('[data-detail]').getByRole('tab', { name: /Revisions/ }).click();
		await shot('desktop-revisions-pending');
		await page.locator('[data-detail] [data-rev="1"]').click();
		await shot('desktop-revisions');
		await page.locator('[data-detail]').getByRole('tab', { name: 'Applies to' }).click();
		await shot('desktop-applies');
		await page.keyboard.press('Escape');
		await page.locator('[data-context-rail] [data-target="g-workers"]').click();
		await shot('desktop-group');

		await page.setViewportSize({ width: 390, height: 800 });
		await page.goto('/context');
		await expect(row(page, 'cli-tools')).toBeVisible();
		await shot('phone-list');
		await row(page, 'cli-tools').click();
		await shot('phone-detail');
	});
});

test('back closes the open entry and stays on the context page', async ({ page }) => {
	await page.setViewportSize({ width: 504, height: 800 });
	await stub(page);
	await page.goto('/context');
	const detail = page.locator('[data-detail]');

	await row(page, 'cli-tools').click();
	await expect(detail.locator('[data-detail-slug]')).toHaveText('cli-tools');
	await detail.getByRole('tab', { name: /Revisions/ }).click();
	await expect(detail.locator('[data-rev="1"]')).toBeVisible();
	await page.goBack();
	await expect(detail).toHaveCount(0);
	await expect(page).toHaveURL(/\/context$/);
	await expect(row(page, 'cli-tools')).toBeVisible();

	await row(page, 'cli-tools').click();
	await expect(detail).toBeVisible();
	await detail.getByRole('button', { name: '← Back' }).click();
	await expect(detail).toHaveCount(0);
	await page.goBack();
	await expect(page).not.toHaveURL(/\/context/);
});

test('back with unsaved edits asks before closing the entry', async ({ page }) => {
	await page.setViewportSize({ width: 504, height: 800 });
	await stub(page);
	await page.goto('/context');
	const detail = page.locator('[data-detail]');
	await row(page, 'cli-tools').click();
	await detail.getByRole('textbox', { name: 'Body' }).fill('an unsaved edit');
	await page.goBack();
	const dialog = page.getByRole('dialog');
	await expect(dialog).toBeVisible();
	await dialog.getByRole('button', { name: 'Keep editing' }).click();
	await expect(detail.getByRole('textbox', { name: 'Body' })).toHaveValue('an unsaved edit');
	await page.goBack();
	await page.getByRole('dialog').getByRole('button', { name: 'Leave without saving' }).click();
	await expect(detail).toHaveCount(0);
	await expect(page).toHaveURL(/\/context$/);
});

test('a deep link opens the entry and its Back closes it on the page', async ({ page }) => {
	await page.setViewportSize({ width: 504, height: 800 });
	await stub(page);
	await page.goto('/context?review=item-2');
	const detail = page.locator('[data-detail]');
	await expect(detail.locator('[data-detail-slug]')).toHaveText('background-first');
	await detail.getByRole('button', { name: '← Back' }).click();
	await expect(detail).toHaveCount(0);
	await expect(page).toHaveURL(/\/context/);
	await expect(row(page, 'cli-tools')).toBeVisible();
});

test('a narrow page picks its scope from one dropdown', async ({ page }) => {
	await page.setViewportSize({ width: 412, height: 800 });
	const { calls } = await stub(page);
	await page.goto('/context');
	const scope = page.locator('[data-context-scope]');
	const select = scope.getByRole('combobox', { name: 'Targets' });
	await expect(select).toBeVisible();
	await expect(select).toHaveValue('__all__');
	expect((await scope.boundingBox())!.height).toBeLessThan(60);
	expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true);

	await expect(select.locator('optgroup').first()).toHaveAttribute('label', 'Groups');
	const values = await select.locator('option').evaluateAll((os) => os.map((o) => (o as HTMLOptionElement).value));
	for (const id of ['g-personal', 'g-workers', ...MACHINES.map((x) => x.id)]) expect(values).toContain(id);
	const texts = await select.locator('option:not([value="__new__"])').allTextContents();
	for (const t of texts) expect(t).toMatch(/ · \d+$/);
	await expect(select.locator('option[value="box-b"]')).toContainText('(offline)');

	await select.selectOption('worker-1');
	await expect(page.locator('[data-band]')).toContainText('worker-1');
	await expect(row(page, 'release-pipeline')).toHaveCount(0);
	const inGroups = page.locator('[data-band-in]');
	const [inLabel, firstGroup] = await Promise.all([
		inGroups.getByText('in', { exact: true }).boundingBox(),
		inGroups.locator('[data-pill="group"]').first().boundingBox()
	]);
	expect(Math.abs(inLabel!.y + inLabel!.height / 2 - (firstGroup!.y + firstGroup!.height / 2))).toBeLessThan(4);
	expect(firstGroup!.x).toBeGreaterThan(inLabel!.x);
	await select.selectOption('__all__');
	await expect(page.locator('[data-band]')).toHaveCount(0);

	await select.selectOption('__new__');
	await expect(select).toHaveValue('__all__');
	const name = page.getByRole('textbox', { name: 'Group name' });
	await name.fill('Build farm');
	await name.press('Enter');
	await expect.poll(() => calls.find((c) => c.path === '/context/groups')?.body).toEqual({ name: 'Build farm', machine_ids: [] });
	await expect(page.locator('[data-band]')).toContainText('Build farm');
	await expect(select).toHaveValue('g-3');
	await expect(page.locator('[data-context-rail] button[data-target]')).toHaveCount(0);
});

test('a wide page keeps the target rail and the plain header switches', async ({ page }) => {
	await page.setViewportSize({ width: 1600, height: 900 });
	await stub(page);
	await page.goto('/context');
	await expect(page.locator('[data-context-rail] [data-target="worker-1"]')).toBeVisible();
	await expect(page.locator('[data-context-scope]')).toHaveCount(0);
	for (const name of ['Show', 'View']) {
		const g = page.getByRole('radiogroup', { name });
		await expect(g).toBeVisible();
		await expect(g).not.toHaveClass(/\baccent\b/);
	}
});

test('applies-to chips and the reach switch show what is selected', async ({ page }) => {
	await page.setViewportSize({ width: 504, height: 900 });
	await stub(page);
	await page.goto('/context');
	await row(page, 'worker-bake-checklist').click();
	const detail = page.locator('[data-detail]');
	await detail.getByRole('tab', { name: 'Applies to' }).click();
	const applies = detail.locator('[data-applies]');
	const workers = applies.locator('[data-chip="g-workers"]');
	const personal = applies.locator('[data-chip="g-personal"]');
	await expect(workers).toHaveAttribute('aria-pressed', 'true');
	await expect(personal).toHaveAttribute('aria-pressed', 'false');
	await expect(workers.locator('svg')).toHaveCount(1);
	await expect(personal.locator('svg')).toHaveCount(0);
	const [on, off] = await Promise.all([workers, personal].map((c) => c.evaluate((el) => getComputedStyle(el).backgroundColor)));
	expect(on).not.toEqual(off);

	await personal.click();
	await expect(personal).toHaveAttribute('aria-pressed', 'true');
	await expect(personal.locator('svg')).toHaveCount(1);

	const long = applies.locator('[data-chip="carol-workstation-with-a-rather-long-hostname"]');
	const reach = applies.getByRole('radiogroup', { name: 'Whose machines' });
	await reach.getByRole('radio', { name: "all users' machines" }).click();
	await expect(reach.getByRole('radio', { name: "all users' machines" })).toHaveAttribute('aria-checked', 'true');
	const [active, idle] = await Promise.all(
		["all users' machines", 'my machines'].map((n) =>
			reach.getByRole('radio', { name: n }).evaluate((el) => getComputedStyle(el).backgroundColor)
		)
	);
	expect(active).not.toEqual(idle);
	await expect(reach).toHaveClass(/\baccent\b/);
	await expect(long).toBeVisible();
	const text = await long.evaluate((el) => (el.textContent ?? '').trim());
	expect(text).toBe('carol-workstation-with-a-rather-long-hostname');
	const [chip, box] = await Promise.all([long.boundingBox(), applies.boundingBox()]);
	expect(chip!.x + chip!.width).toBeLessThanOrEqual(box!.x + box!.width + 1);

	if (SHOTS) await page.screenshot({ path: `${SHOTS}/phone-applies-504.png` });
});

test.describe('narrow screenshots', () => {
	test.skip(!SHOTS, 'set CONTEXT_SHOTS to a directory to write the review screenshots');

	test('scope dropdown and group band at phone width', async ({ page }) => {
		await page.setViewportSize({ width: 504, height: 800 });
		await stub(page);
		await page.goto('/context');
		await expect(row(page, 'cli-tools')).toBeVisible();
		await page.screenshot({ path: `${SHOTS}/phone-scope-504.png` });
		await page.locator('[data-context-scope] select').selectOption('g-workers');
		await page.screenshot({ path: `${SHOTS}/phone-scope-group-504.png` });
	});
});
