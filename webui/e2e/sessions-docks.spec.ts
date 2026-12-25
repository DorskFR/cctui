import { expect, test } from '@playwright/test';
import { resize, session, stubApi, transcript } from './tiles.fixture';

const SESSIONS = Array.from({ length: 24 }, (_, i) => session(i));

const SIZES = [
	{ width: 1920, height: 960 },
	{ width: 3440, height: 1440 }
];

for (const nav of ['bottom', 'top'] as const)
	test(`the list keeps both docked panels: ${nav} nav`, async ({ page }) => {
		await page.setViewportSize(SIZES[0]);
		await stubApi(page, SESSIONS, {
			settings: {
				spawnDock: { enabled: true, side: 'right' },
				statsDock: { enabled: true, side: 'left' },
				display: { nav }
			},
			conversation: transcript
		});
		await page.goto('/sessions', { waitUntil: 'domcontentloaded' });
		for (const size of SIZES)
			await test.step(`${size.width}x${size.height}`, async () => {
				await resize(page, size);
				await expect(page.locator('aside.dock')).toHaveCount(2, { timeout: 30_000 });
				expect(
					await page.evaluate(
						() => getComputedStyle(document.querySelector('main.content')!).paddingLeft
					)
				).not.toBe('0px');
			});
	});
