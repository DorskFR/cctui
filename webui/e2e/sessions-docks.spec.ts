import { expect, test } from '@playwright/test';
import { session, stubApi, transcript } from './tiles.fixture';

const SESSIONS = Array.from({ length: 24 }, (_, i) => session(i));

for (const nav of ['bottom', 'top'] as const) {
	for (const [width, height] of [
		[1920, 960],
		[3440, 1440]
	] as const) {
		test(`the list keeps both docked panels: ${nav} nav, ${width}x${height}`, async ({ page }) => {
			await page.setViewportSize({ width, height });
			await stubApi(page, SESSIONS, {
				settings: {
					spawnDock: { enabled: true, side: 'right' },
					statsDock: { enabled: true, side: 'left' },
					display: { nav }
				},
				conversation: transcript
			});
			await page.goto('/sessions', { waitUntil: 'domcontentloaded' });
			await expect(page.locator('aside.dock')).toHaveCount(2, { timeout: 30_000 });
			expect(
				await page.evaluate(
					() => getComputedStyle(document.querySelector('main.content')!).paddingLeft
				)
			).not.toBe('0px');
		});
	}
}
