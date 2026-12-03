import type { Page } from '@playwright/test';
import { waitForDrawerOpen } from './drawer.fixture';
import { session, stubApi } from './tiles.fixture';

export const SOURCE = { ...session(2), bucket: 'done' };

export const OUTCOME = {
	id: 'o-bar',
	session_id: SOURCE.id,
	status: 'result',
	headline:
		'The passkey code follows the same security rules as the reference service, with only small differences (the backup flag is never refreshed). The real issue is that the 4 passkey email templates are still…',
	body: 'The **backup flag** is read once at registration and never refreshed.\n\n- Email templates: still placeholders\n- Everything else matches the reference implementation.\n\n```\nkubectl -n workloads rollout restart deployment/passkey-mailer --context production-eu-west-1 --timeout=300s\n```',
	evidence: [
		'src/auth/passkey/templates/a/really/long/path/that/never/breaks/because/it/has/no/spaces/registration-confirmation.html',
		'https://github.com/example/service/pull/123'
	],
	source: 'tool',
	created_at: new Date().toISOString()
};

export const FINAL_REPLY = '…the email templates are the only gap; everything else matches the reference implementation.';

export function conversation(extra: unknown[] = []) {
	const base = Date.now() - 120_000;
	return [
		{ type: 'text', content: '▷ User: Compare the passkey code with the reference service.', meta: false, ts: base, seq: 0 },
		{ type: 'text', content: FINAL_REPLY, meta: false, ts: base + 60_000, seq: 1 },
		...extra
	];
}

export async function openOutcome(page: Page, opts: { outcome?: Record<string, unknown>; events?: unknown[] } = {}) {
	await stubApi(page, [{ ...SOURCE, latest_outcome: { ...OUTCOME, ...opts.outcome } }], {
		conversation: () => opts.events ?? conversation()
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await waitForDrawerOpen(page);
	await page.locator('[data-journey="activity"]').waitFor();
}

export const bar = (page: Page) => page.getByTestId('outcome-status');
export const panel = (page: Page) => page.getByTestId('outcome-details');
