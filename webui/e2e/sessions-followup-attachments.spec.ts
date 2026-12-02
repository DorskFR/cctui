import { expect, test, type Page, type Request } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SOURCE = {
	...session(0),
	name: 'cold source',
	adapter_id: 'claude-code',
	bucket: 'done',
	last_activity_at: new Date(Date.now() - 2 * 3_600_000).toISOString()
};
const INSTRUCTION = 'how can this have happened?';
const FILE = { name: 'signal-shot.txt', mimeType: 'text/plain', buffer: Buffer.from('attached evidence') };

interface Stub {
	followups: Request[];
	spawns: Request[];
}

async function stubCold(page: Page): Promise<Stub> {
	await stubApi(page, [SOURCE]);
	const stub: Stub = { followups: [], spawns: [] };
	await page.route(
		(url) => url.pathname === '/api/v1/machines/resources',
		(route) =>
			route.fulfill({
				json: [
					{
						machine_id: SOURCE.machine_id,
						name: SOURCE.machine_name,
						display_name: SOURCE.machine_name,
						hue: null,
						liveness: 'online',
						last_seen_at: SOURCE.last_heartbeat,
						resources: null,
						updated_at: null
					}
				]
			})
	);
	await page.route(
		(url) => url.pathname === '/api/v1/sessions/recent-dirs',
		(route) => route.fulfill({ json: [SOURCE.working_dir] })
	);
	await page.route(
		(url) => url.pathname === `/api/v1/sessions/${SOURCE.id}/brief`,
		(route) => route.fulfill({ json: { markdown: '**User:**\n\nhi', sessions: null } })
	);
	await page.route(
		(url) => /^\/api\/v1\/sessions\/[^/]+\/followup$/.test(url.pathname),
		(route) => {
			stub.followups.push(route.request());
			return route.fulfill({ status: 500, json: { error: 'files must go through the spawn form' } });
		}
	);
	await page.route(
		(url) => url.pathname === '/api/v1/sessions/spawn',
		(route) => {
			stub.spawns.push(route.request());
			return route.fulfill({ json: { command_id: 'cmd-1', status: 'dispatched', session_id: null } });
		}
	);
	return stub;
}

test.use({ viewport: { width: 1536, height: 900 } });

test('a cold send with a staged file launches the follow-up carrying that file', async ({ page }) => {
	test.setTimeout(60_000);
	const stub = await stubCold(page);
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	const composer = page.locator('[data-journey="composer"]');
	await composer.waitFor();
	await composer.locator('textarea').first().fill(INSTRUCTION);
	await composer.locator('input[type="file"]').first().setInputFiles(FILE);
	await expect(composer.locator('textarea').first()).toHaveValue(new RegExp(`\\[${FILE.name}\\]`));
	await composer.locator('textarea').first().press('Enter');

	const dialog = page.locator('dialog[open]').first();
	await expect(dialog).toBeVisible();
	await expect(dialog).toContainText(FILE.name);
	expect(stub.followups).toHaveLength(0);

	const button = dialog.getByRole('button', { name: /^Launch/ });
	await expect(button).toBeEnabled();
	await button.click();
	await expect.poll(() => stub.spawns.length, { timeout: 20_000 }).toBe(1);

	const body = stub.spawns[0].postDataBuffer()?.toString('utf8') ?? '';
	expect(body).toContain(`filename="${FILE.name}"`);
	expect(body).toContain('attached evidence');
	const request = JSON.parse(/name="request"\r\n\r\n(.*?)\r\n--/s.exec(body)?.[1] ?? '{}');
	expect(request.prompt).toContain(`[${FILE.name}]`);
	expect(request.prompt).toContain(INSTRUCTION);
	expect(request.parent_session_id).toBe(SOURCE.id);
	expect(stub.followups).toHaveLength(0);
});
