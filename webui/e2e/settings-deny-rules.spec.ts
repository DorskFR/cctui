import { type Page, expect, test } from '@playwright/test';
import { resize, session, stubApi } from './tiles.fixture';

const SHOTS = process.env.DENY_SHOTS;
const shot = async (page: Page, name: string) => {
	if (SHOTS) await page.screenshot({ path: `${SHOTS}/${name}.png`, animations: 'disabled' });
};
const overflow = (page: Page) =>
	page.evaluate(() => (document.scrollingElement as Element).scrollWidth - innerWidth);

const SIZES = [
	['desktop', { width: 1280, height: 800 }],
	['phone', { width: 390, height: 844 }]
] as const;

for (const [device, viewport] of SIZES) {
	test(`${device}: a deny rule is added with the keyboard and saved`, async ({ page }) => {
		await page.setViewportSize(viewport);
		await stubApi(page, [session(0)]);
		let data: Record<string, unknown> = {};
		await page.route('**/api/v1/settings', (r) => {
			if (r.request().method() === 'PUT') data = r.request().postDataJSON().data;
			return r.fulfill({ json: { version: 1, data } });
		});
		await page.goto('/settings/sessions');
		await page.getByRole('button', { name: /Deny rules/ }).click();
		const sheet = page.locator('[data-editor-sheet]');
		await expect(sheet.getByRole('switch')).toHaveCount(3);
		for (const s of await sheet.getByRole('switch').all())
			await expect(s).toHaveAttribute('aria-checked', 'false');
		await sheet.getByRole('switch', { name: 'Force push without lease' }).press('Space');
		await sheet.getByRole('textbox', { name: 'Add a rule' }).fill('Bash(npm publish *)');
		await page.keyboard.press('Enter');
		await expect(sheet.locator('[data-deny-rule]')).toHaveCount(1);
		await shot(page, `${device}-deny`);
		expect(await overflow(page)).toBeLessThanOrEqual(0);
		await expect
			.poll(() => (data.denyRules as { rule: string; on: boolean }[] | undefined)?.at(-1))
			.toEqual({ rule: 'Bash(npm publish *)', on: true });
	});

}

test("a session's settings show the safety ones locked", async ({ page }) => {
	// Opened on the phone, where nothing else reaches it through the menu.
	const sizes = [...SIZES].reverse();
	await page.setViewportSize(sizes[0][1]);
	const target = { ...session(4), adapter_id: 'claude-code' };
	await stubApi(page, [target]);
	await page.route('**/api/v1/sessions/*/settings', (r) =>
		r.fulfill({
			json: {
				skip_rules: false,
				allow_worktrees: false,
				worktrees_blocked: true,
				locked: ['hook_policy', 'soft_limits', 'secret_scrubbing'].map((setting) => ({ setting, on: true }))
			}
		})
	);
	await page.goto(`/sessions/${target.id}`);
	await page.locator('[data-journey="actions"]').click();
	await page.getByRole('menuitem', { name: 'Session settings' }).click();
	for (const [device, viewport] of sizes)
		await test.step(device, async () => {
			await resize(page, viewport);
			const locked = page.locator('[data-locked]');
			await expect(locked.locator('[data-setting]')).toHaveCount(3);
			await expect(locked.locator('button, input, [role="switch"]')).toHaveCount(0);
			await expect(page.locator('[data-setting="worktrees"]').getByRole('switch')).toBeVisible();
			await shot(page, `${device}-session`);
			expect(await overflow(page)).toBeLessThanOrEqual(0);
		});
});
