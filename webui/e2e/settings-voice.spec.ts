import { expect, test, type Page } from '@playwright/test';
import { stubDrawer } from './drawer.fixture';

const SHOTS = process.env.SETTINGS_SHOTS_DIR;
const BEFORE = process.env.SETTINGS_BEFORE === '1';
const WORDS = 'stop, wait, hold on, arrête, attends';

/** The voice settings, and what the page saves of them. */
async function open(page: Page, voice: Record<string, unknown> = {}) {
	await stubDrawer(page, { turns: 3 });
	const saved: Record<string, unknown>[] = [];
	let data: Record<string, unknown> = { voice };
	await page.route('**/api/v1/settings', async (r) => {
		if (r.request().method() === 'PUT') {
			data = r.request().postDataJSON().data;
			saved.push(data.voice as Record<string, unknown>);
		}
		await r.fulfill({ json: { version: 1, data, revision: String(saved.length) } });
	});
	await page.route('**/api/v1/voice/config', (r) =>
		r.fulfill({
			json: { enabled: true, stt: true, tts: true, stt_model: 'parakeet', stt_language: null, tts_model: 'kokoro', tts_voice: 'af_heart', tts_format: 'opus' }
		})
	);
	await page.goto('/settings/notifications#voice');
	await expect(row(page, 'Interrupt by talking')).toBeVisible();
	await page.evaluate(() => document.fonts.ready);
	return saved;
}

const row = (page: Page, label: string) =>
	page.locator('#voice[data-setting-section] [data-setting-row]', { has: page.getByText(label, { exact: true }) });

/** Texts of a settings page that do not show in full. A choice has a touch area
 *  larger than what is drawn, so its words are measured. */
const cut = (page: Page) =>
	page.evaluate(() => {
		const words = (el: HTMLElement) => {
			const range = document.createRange();
			range.selectNodeContents(el);
			return range.getBoundingClientRect();
		};
		const isCut = (el: HTMLElement) => {
			if (el.getAttribute('role') !== 'radio') return el.scrollHeight > el.clientHeight + 1 || el.scrollWidth > el.clientWidth + 1;
			const [text, box] = [words(el), el.getBoundingClientRect()];
			return text.left < box.left || text.right > box.right || text.height > box.height;
		};
		return [...document.querySelectorAll<HTMLElement>('[data-setting-row] .lbl, [data-row-help], [data-setting-row] [role="radio"]')]
			.filter((el) => el.offsetParent && isCut(el))
			.map((el) => el.textContent?.trim().slice(0, 60));
	});

for (const { width, height, touch } of [
	{ width: 390, height: 844, touch: true },
	{ width: 1280, height: 900, touch: false }
]) {
	test.describe(`${width}px`, () => {
		test.use({ viewport: { width, height }, hasTouch: touch, isMobile: touch });

		test('every setting shows its whole text, and the page fits', async ({ page }) => {
			// Tall enough for the bars of the app not to cover a part of the picture.
			if (SHOTS) await page.setViewportSize({ width, height: 4000 });
			await open(page, { bargeIn: true });
			if (SHOTS) {
				const name = BEFORE ? 'before' : 'after';
				await page.locator('#voice[data-setting-section]').screenshot({ path: `${SHOTS}/voice-${name}-${width}.png` });
				await page.goto('/settings/sessions');
				const sessions = page.locator('[data-settings-page="sessions"]');
				await expect(sessions.locator('[data-setting-row]:visible').first()).toBeVisible();
				await sessions.screenshot({ path: `${SHOTS}/sessions-${name}-${width}.png` });
				if (BEFORE) return;
				await page.setViewportSize({ width, height });
				await page.goto('/settings/notifications#voice');
				await expect(row(page, 'Interrupt by talking')).toBeVisible();
			}
			expect(await cut(page)).toEqual([]);
			const help = row(page, 'Send dictation automatically').locator('[data-row-help]');
			await expect(help).toContainText('instead of leaving');
			await expect(row(page, 'Send dictation automatically').getByRole('button', { name: 'More information' })).toHaveCount(0);
			await expect(row(page, 'Echo cancelling').getByRole('button', { name: 'More information' }), 'it says more').toHaveCount(1);
			expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
			const words = page.getByRole('textbox', { name: 'Stop words' });
			await expect(words).toHaveValue(WORDS);
			expect(await words.evaluate((el) => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight + 1), 'all of the words show').toBe(true);
		});

		test('seconds are picked on a slider, by hand and by key, and saved where it is let go', async ({ page }) => {
			const saved = await open(page, { bargeIn: true });
			const slider = page.getByRole('slider', { name: 'Talk for at least' });
			await expect(slider).toHaveValue('400');
			await expect(row(page, 'Talk for at least').locator('output')).toHaveText('0.4 s');
			await slider.scrollIntoViewIfNeeded();
			const box = await slider.boundingBox();
			if (!box) throw new Error('no slider');
			if (touch) expect(box.height).toBeGreaterThanOrEqual(44);
			const y = box.y + box.height / 2;
			await page.mouse.move(box.x + box.width * 0.2, y);
			await page.mouse.down();
			for (const at of [0.4, 0.6, 0.8]) await page.mouse.move(box.x + box.width * at, y);
			const shown = Number((await row(page, 'Talk for at least').locator('output').textContent())?.replace(' s', ''));
			expect(shown).toBeGreaterThan(1.4);
			await page.waitForTimeout(1200);
			expect(saved, 'not while it is held').toEqual([]);
			await page.mouse.up();
			await expect.poll(() => saved.at(-1)?.bargeInMs).toBe(shown * 1000);
			await page.waitForTimeout(1200);
			expect(saved).toHaveLength(1);

			const pause = page.getByRole('slider', { name: 'End of turn after' });
			await pause.focus();
			await page.keyboard.press('ArrowRight');
			await expect.poll(() => saved.at(-1)?.endOfTurnMs).toBe(2250);
			await expect(row(page, 'End of turn after').locator('output')).toHaveText('2.25 s');
			await page.getByRole('slider', { name: 'Wait before replying' }).focus();
			await page.keyboard.press('Home');
			await expect.poll(() => saved.at(-1)?.replyDelayMs).toBe(0);
		});

		test('how loud and the stop words are saved, and what does not apply is greyed out', async ({ page }) => {
			const saved = await open(page);
			await expect(page.getByRole('slider', { name: 'Talk for at least' })).toBeDisabled();
			await expect(page.getByRole('textbox', { name: 'Stop words' })).toBeEnabled();
			await row(page, 'Interrupt by talking').getByRole('switch').click();
			await expect(page.getByRole('slider', { name: 'Talk for at least' })).toBeEnabled();
			await page.getByRole('radio', { name: 'Any voice' }).click();
			await expect.poll(() => saved.at(-1)).toMatchObject({ bargeIn: true, bargeInLevel: 'any' });
			const words = page.getByRole('textbox', { name: 'Stop words' });
			await words.fill('basta , Stop,');
			await words.press('Tab');
			await expect.poll(() => saved.at(-1)?.stopWords).toEqual(['basta', 'Stop']);
			await expect(words).toHaveValue('basta, Stop');
			await words.fill('');
			await words.press('Tab');
			await expect.poll(() => saved.at(-1)?.stopWords).toEqual([]);
			await page.reload();
			await expect(words).toHaveValue('');
			await expect(page.getByRole('radio', { name: 'Any voice' })).toBeChecked();
		});
	});
}
