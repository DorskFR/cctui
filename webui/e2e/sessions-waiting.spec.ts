import { expect, test, type Page } from '@playwright/test';
import { SESSIONS, stubDrawer } from './drawer.fixture';

const SHOTS = process.env.WAITING_SHOTS_DIR;
const ago = (min: number) => new Date(Date.now() - min * 60_000).toISOString();
const at = (n: number) => SESSIONS[n].id as string;

const LIST = [
	{ kind: 'permission', ref_id: 'r1', session_id: at(1), session_label: 'shop', title: 'Bash', detail: 'git push', cut: false, blocking: true, created_at: ago(3) },
	{ kind: 'question', ref_id: at(2), session_id: at(2), session_label: 'garden', title: 'Which colour should the button have?', cut: false, blocking: true, created_at: ago(9) },
	{ kind: 'plan', ref_id: at(3), session_id: at(3), session_label: 'trip planner', title: 'Move the store to the new server', cut: true, blocking: true, created_at: ago(40) },
	{ kind: 'user_action', ref_id: 'a1', session_id: at(4), session_label: 'house', title: 'Plug in the blue key', detail: 'Then press it once.', cut: false, blocking: false, created_at: ago(130) },
	{ kind: 'context', ref_id: 'c1', title: 'Prefer short answers', detail: 'Answer in at most five lines.', cut: false, blocking: false, created_at: ago(1500) }
];
const ITEMS = () => LIST;
const NOTICE = {
	id: 'n1', user_id: 'u1', kind: 'limit_reset', severity: 'info', title: 'Weekly limit reset', body: 'The account is available again.',
	actions: [], state: 'delivered', repeat_count: 1, created_at: ago(20), updated_at: ago(20)
};

async function open(page: Page, items: object[]) {
	let list = items;
	const sent: { type: string }[] = [];
	const ticks: string[] = [];
	await stubDrawer(page);
	await page.route('**/api/v1/waiting', (r) => r.fulfill({ json: { items: list } }));
	await page.route('**/api/v1/notifications?**', (r) =>
		r.fulfill({ json: { notifications: [NOTICE], unread: 1, has_more: false } })
	);
	await page.route('**/user-actions/*/tick', (r) => {
		ticks.push(new URL(r.request().url()).pathname);
		return r.fulfill({ json: { session_id: at(4), items: [] } });
	});
	let push = (_: object) => {};
	await page.routeWebSocket(/\/api\/v1\/ws(\?|$)/, (ws) => {
		push = (f) => ws.send(JSON.stringify(f));
		ws.onMessage((d) => sent.push(JSON.parse(String(d))));
	});
	await page.goto('/sessions');
	return { sent, ticks, push: (f: object) => push(f), set: (next: object[]) => (list = next) };
}

/** Longer than presses are ignored after rows moved. */
const SETTLED = 800;
const bell = (page: Page) => page.getByRole('button', { name: /^Notifications/ });
const shot = async (page: Page, name: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, animations: 'disabled' });
};

for (const [name, size] of [
	['phone', { width: 390, height: 844 }],
	['desktop', { width: 1280, height: 800 }]
] as const) {
	test.describe(`waiting on ${name}`, () => {
		test.use({ viewport: size, hasTouch: name === 'phone' });

		test('the bell lists what waits and answers in place', async ({ page }) => {
			const app = await open(page, ITEMS());
			await expect(bell(page)).toContainText('5');
			await shot(page, `${name}-closed`);
			await bell(page).click();
			await expect(page.getByRole('heading', { name: 'Waiting for you' })).toBeVisible();
			await expect(page.getByRole('tab')).toHaveCount(0);
			await expect(page.getByText('Which colour should the button have?')).toBeVisible();
			await page.waitForTimeout(SETTLED);
			await shot(page, `${name}-waiting`);
			const width = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
			expect(width).toBeLessThanOrEqual(0);

			app.set(ITEMS().filter((i) => i.ref_id !== 'r1'));
			await page.getByRole('button', { name: 'Allow', exact: true }).click();
			await expect(bell(page)).toContainText('4');
			expect(app.sent).toContainEqual(
				expect.objectContaining({ type: 'permission_response', session_id: at(1), request_id: 'r1', behavior: 'allow' })
			);
			await expect(page.getByText('Answered: Allow')).toBeVisible();
			await shot(page, `${name}-answered`);
			await page.waitForTimeout(SETTLED);
			await page.getByRole('button', { name: 'Done', exact: true }).click();
			await expect.poll(() => app.ticks.length).toBe(1);

			await page.getByText('Weekly limit reset').scrollIntoViewIfNeeded();
			await expect(page.getByText('Weekly limit reset')).toBeInViewport();
			await shot(page, `${name}-news`);
		});

		test('a new prompt reaches the bell without a reload', async ({ page }) => {
			const app = await open(page, []);
			await expect(bell(page)).toBeVisible();
			await expect(bell(page)).not.toContainText(/\d/);
			await test.step('an empty list says so', async () => {
				await bell(page).click();
				await expect(page.getByRole('heading', { name: 'Waiting for you' })).toHaveCount(0);
				await expect(page.getByText('Weekly limit reset')).toBeVisible();
				await page.waitForTimeout(400);
				await shot(page, `${name}-empty`);
				await page.keyboard.press('Escape');
				await expect(page.getByText('Weekly limit reset')).toBeHidden();
			});
			app.set(ITEMS().slice(0, 1));
			app.push({ type: 'permission_request', session_id: at(1), request_id: 'r1', tool_name: 'Bash', description: 'Bash', input_preview: '{}' });
			await expect(bell(page)).toContainText('1');
			await bell(page).click();
			await expect(page.getByText('Weekly limit reset')).toBeVisible();
			await page.waitForTimeout(SETTLED);
			await page.getByText('Permission · shop').click();
			await expect(page).toHaveURL(new RegExp(`session=${at(1)}`));
		});

		test('one double click approves one command, and a new one never lands under it', async ({ page }) => {
			const second = { ...ITEMS()[0], ref_id: 'r2', session_id: at(5), session_label: 'attic', detail: 'rm -rf build', created_at: ago(4) };
			const app = await open(page, [ITEMS()[0], second]);
			await bell(page).click();
			const allow = page.getByRole('button', { name: 'Allow', exact: true });
			await expect(allow).toHaveCount(2);
			await page.waitForTimeout(SETTLED);
			const sent = () => app.sent.filter((f) => f.type === 'permission_response');
			const box = (await allow.first().boundingBox())!;
			const x = box.x + box.width / 2;
			const y = box.y + box.height / 2;
			app.set([second]);
			await page.mouse.click(x, y);
			for (const pause of [60, 120, 150]) {
				await page.waitForTimeout(pause);
				await page.mouse.click(x, y);
			}
			expect(sent()).toHaveLength(1);
			await expect(page).toHaveURL(/\/sessions$/);
			expect(sent()[0]).toMatchObject({ request_id: 'r1', behavior: 'allow' });

			app.set([{ ...second, ref_id: 'r3', session_label: 'cellar', detail: 'rm -rf /data', created_at: ago(0) }, second]);
			app.push({ type: 'permission_request', session_id: at(6), request_id: 'r3', tool_name: 'Bash', description: 'Bash', input_preview: '{}' });
			await expect(page.getByText('rm -rf /data')).toBeInViewport();
			// The rows moved: a press meant for the one before does nothing.
			const under = (await page.getByRole('button', { name: 'Allow', exact: true }).first().boundingBox())!;
			await page.mouse.click(under.x + under.width / 2, under.y + under.height / 2);
			expect(sent()).toHaveLength(1);
			const rows = await page.locator('[data-tsu="NotificationItem"]').allInnerTexts();
			expect(rows[0]).toContain('rm -rf /data');
		});

		test('no command is allowed while its end is hidden', async ({ page }) => {
			const long = (n: number, detail: string) => ({ ...LIST[0], ref_id: `w${n}`, session_id: at(n), detail, created_at: ago(n) });
			const app = await open(page, [
				long(5, `echo ${'安'.repeat(41)} && rm -rf ~`),
				long(6, `echo ${'W'.repeat(41)} && rm -rf ~`),
				long(7, 'git push')
			]);
			await bell(page).click();
			await expect(page.getByText('git push')).toBeVisible();
			await expect(page.getByRole('button', { name: 'Allow', exact: true })).toHaveCount(1);
			await expect(page.getByText('Weekly limit reset')).toBeVisible();
			await page.waitForTimeout(SETTLED);
			// Text that turns out longer than expected: the press itself is refused.
			await page.locator('[data-tsu="NotificationItem"] p', { hasText: 'git push' }).evaluate((el) => (el.style.cssText = 'display:block;height:1em;overflow:hidden;width:4em'));
			await page.getByRole('button', { name: 'Allow', exact: true }).click();
			await expect(page.getByText(/Read the whole text first/)).toBeVisible();
			expect(app.sent.filter((f) => f.type === 'permission_response')).toHaveLength(0);
		});

	});
}
