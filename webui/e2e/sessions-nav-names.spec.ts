import { expect, test } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

test.use({ viewport: { width: 390, height: 844 } });

for (const [path, name] of [
	['/sessions', 'Sessions'],
	['/schedules', 'Schedules'],
	['/webhooks', 'Webhooks']
]) {
	test(`the phone bar shows the name of the open page only, whole: ${name}`, async ({ page }) => {
		await stubApi(page, [session(0)]);
		await page.goto(path);
		const bar = page.locator('nav.bar');
		await expect(bar.getByRole('link', { name, exact: true })).toHaveAttribute('aria-current', 'page');
		const shown = await bar.locator('.lbl').evaluateAll((all) =>
			all
				.map((el) => ({ text: el.textContent, box: el.getBoundingClientRect(), cut: el.scrollWidth > el.clientWidth }))
				.filter((l) => l.box.width > 1)
		);
		expect(shown.map((l) => [l.text, l.cut])).toEqual([[name, false]]);
		expect(shown[0].box.left).toBeGreaterThanOrEqual(0);
		expect(shown[0].box.right).toBeLessThanOrEqual(390);
	});
}
