import { expect, test, type Page, type WebSocketRoute } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const CWD = '/home/alice/widgets';
const SOURCE = { ...session(0), name: 'fresh clone', bucket: 'blocked', working_dir: CWD };
const REQUEST_ID = 'abcd1234#perm1';

const trustRequest = {
	type: 'permission_request',
	session_id: SOURCE.id,
	request_id: REQUEST_ID,
	tool_name: 'WorkspaceTrust',
	description: 'WorkspaceTrust',
	input_preview: JSON.stringify({ cwd: CWD }),
	options: [
		{ option_id: 'trust', name: 'Trust', kind: 'allow_once' },
		{ option_id: 'cancel', name: 'Cancel', kind: 'reject_once' }
	]
};

interface Socket {
	sent: Record<string, unknown>[];
}

async function open(page: Page): Promise<Socket> {
	await stubApi(page, [SOURCE]);
	const socket: Socket = { sent: [] };
	await page.routeWebSocket('**/api/v1/ws', (ws: WebSocketRoute) => {
		ws.onMessage((raw) => {
			const msg = JSON.parse(String(raw)) as Record<string, unknown>;
			socket.sent.push(msg);
			if (msg.type === 'subscribe' && msg.session_id === SOURCE.id) {
				ws.send(JSON.stringify(trustRequest));
				ws.send(JSON.stringify({ type: 'prompts_replayed', session_id: SOURCE.id }));
				ws.send(JSON.stringify({ type: 'prompts_synced' }));
			}
		});
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await page.locator('[data-journey="composer"]').waitFor();
	return socket;
}

const card = (page: Page) => page.getByTestId('trust-card');
const responses = (socket: Socket) => socket.sent.filter((m) => m.type === 'permission_response');

test.describe('folder-trust card', () => {
	test.use({ viewport: { width: 1280, height: 900 } });

	test('a pending trust prompt shows the folder with Trust and Cancel instead of an empty chat', async ({
		page
	}) => {
		const socket = await open(page);

		await expect(card(page)).toBeVisible();
		await expect(card(page)).toContainText('Claude is asking whether to trust');
		await expect(card(page).getByText(CWD, { exact: true })).toHaveAttribute('class', /\bv-code\b/);
		await expect(card(page).getByRole('button', { name: 'Trust', exact: true })).toBeVisible();
		await expect(card(page).getByRole('button', { name: 'Cancel', exact: true })).toBeVisible();
		await expect(page.getByText('No events yet.')).toHaveCount(0);

		// A card that has just come takes no answer yet: the press may have been meant for another.
		await page.waitForTimeout(700);
		await card(page).getByRole('button', { name: 'Trust', exact: true }).click();
		await expect.poll(() => responses(socket).length).toBe(1);
		expect(responses(socket)[0]).toMatchObject({
			session_id: SOURCE.id,
			request_id: REQUEST_ID,
			behavior: 'allow',
			option_id: 'trust'
		});
		await expect(card(page)).toHaveCount(0);
	});

	test('Cancel asks first, then stops the session', async ({ page }) => {
		const socket = await open(page);

		await card(page).getByRole('button', { name: 'Cancel', exact: true }).click();
		const dialog = page.locator('dialog[open]');
		await expect(dialog).toContainText('Stop this session?');
		expect(responses(socket)).toHaveLength(0);

		await dialog.getByRole('button', { name: 'Stop session', exact: true }).click();
		await expect.poll(() => responses(socket).length).toBe(1);
		expect(responses(socket)[0]).toMatchObject({
			request_id: REQUEST_ID,
			behavior: 'deny',
			option_id: 'cancel'
		});
	});
});
