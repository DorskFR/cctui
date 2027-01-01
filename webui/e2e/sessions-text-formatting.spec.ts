import { expect, test, type Locator, type Page } from '@playwright/test';
import { session, stubApi } from './tiles.fixture';

const SESSION = { ...session(0), name: 'formatting', bucket: 'done' };
const EVERYTHING = [
	'## Plan for *today*',
	'Some **bold**, _italic_, ~~gone~~ and `code`, but snake_case and 2*3*4 stay.',
	'',
	'- first, a line that is long enough to wrap in a narrow window so that its second row hangs under the text',
	'  - nested',
	'- [ ] open',
	'- [x] done',
	'',
	'1. one',
	'2. two',
	'',
	'Name | Size | Note',
	'--- | --: | ---',
	'alpha | 12 | *short*',
	'beta | 7 | a note that makes this table wider than a phone, so that it scrolls inside its own bubble',
	'',
	'---',
	'',
	'> quoted **words**'
].join('\n');

async function open(page: Page, before = 0) {
	const t = Date.now() - 60_000;
	const text = (content: string, seq: number) => ({ type: 'text', content, meta: false, ts: t + seq, seq });
	const filler = Array.from({ length: before }, (_, i) => text(`Earlier message ${i + 1}`, i + 1));
	await stubApi(page, [SESSION], {
		conversation: () => [...filler, text(`▷ User: ${EVERYTHING}`, before + 1), text(EVERYTHING, before + 2)]
	});
	await page.goto('/sessions');
	await page.locator('[data-journey="session"] [data-journey="title"]').first().click();
	await page.locator('[data-journey="composer"]').waitFor();
	await expect(page.locator('.line.assistant .bubble table')).toBeVisible();
}
const bar = (page: Page) => page.getByTestId('selection-bar').filter({ visible: true });
const field = (page: Page) => page.locator('[data-journey="composer"] textarea').first();

/** Selects from the start of one element to the end of another, as a drag does. */
async function select(from: Locator, to = from) {
	const end = await to.elementHandle();
	await from.evaluate((a, b) => {
		getSelection()?.setBaseAndExtent(a, 0, b as Node, (b as Node).childNodes.length);
	}, end);
}

const inside = async (page: Page, inner: Locator) => {
	const box = (await inner.boundingBox())!;
	const size = page.viewportSize()!;
	expect(box.x).toBeGreaterThanOrEqual(0);
	expect(box.y).toBeGreaterThanOrEqual(0);
	expect(box.x + box.width).toBeLessThanOrEqual(size.width);
	expect(box.y + box.height).toBeLessThanOrEqual(size.height);
	return box;
};

test.describe('formatting on a wide window', () => {
	test.use({ viewport: { width: 1280, height: 900 } });

	test('own messages are drawn like the agent\'s, and a wide table scrolls by itself', async ({ page }) => {
		await open(page);
		for (const role of ['user', 'assistant']) {
			const bubble = page.locator(`.line.${role} .bubble`);
			await expect(bubble.locator('table td')).toHaveCount(6);
			await expect(bubble.locator('ol > li')).toHaveCount(2);
			await expect(bubble.locator('ul ul > li')).toHaveCount(1);
			await expect(bubble.locator('del')).toHaveText('gone');
			await expect(bubble.locator('hr')).toHaveCount(1);
		}
		await expect(page.locator('.line.user .md-h strong')).toHaveText('today');
		await expect(page.locator('.line.assistant .md-h em')).toHaveText('today');
		await page.setViewportSize({ width: 390, height: 844 });
		const fits = await page.locator('.conv').evaluate((el) => el.scrollWidth <= el.clientWidth);
		expect(fits).toBe(true);
	});

	test('a selection in a message is answered as Markdown, once per press', async ({ page }) => {
		await open(page);
		const list = page.locator('.line.assistant .bubble ol');
		await select(list);
		await inside(page, bar(page));
		await bar(page).getByRole('button', { name: 'Reply to this' }).click();
		await expect(field(page)).toHaveValue('> 1. one\n> 2. two\n\n');
		await expect(field(page)).toBeFocused();
		await expect(bar(page)).toHaveCount(0);

		await page.locator('.line.user .bubble del').dblclick();
		await bar(page).getByRole('button', { name: 'Reply to this' }).click();
		await expect(field(page)).toHaveValue('> 1. one\n> 2. two\n\n> ~~gone~~\n\n');
	});

	test('the bar leaves the selection and the focus alone, and goes with the selection', async ({ page }) => {
		await open(page, 60);
		const words = page.locator('.line.assistant .bubble blockquote');
		await select(words);
		await expect(bar(page)).toBeVisible();
		expect(await page.evaluate(() => getSelection()?.toString())).toContain('quoted words');
		expect(await page.evaluate(() => !!document.activeElement?.closest('[data-testid="selection-bar"]'))).toBe(false);

		await page.keyboard.press('Escape');
		await expect(bar(page)).toHaveCount(0);
		await expect(page.locator('[data-journey="composer"]')).toBeVisible();

		await select(page.locator('.line.assistant .bubble del'));
		await expect(bar(page)).toBeVisible();
		await page.locator('.conv').evaluate((el) => (el.scrollTop = 0));
		await expect(bar(page)).toHaveCount(0);

		await page.locator('.conv').evaluate((el) => (el.scrollTop = el.scrollHeight));
		await select(page.locator('.line.user .bubble blockquote'), page.locator('.line.assistant .bubble .md-h'));
		await page.waitForTimeout(300);
		await expect(bar(page)).toHaveCount(0);
	});

	test('formats the selected text of the message field, and undo takes back one step', async ({ page }) => {
		await open(page);
		await field(page).click();
		await page.keyboard.type('ship the new page today');
		await field(page).evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(9, 17));
		await inside(page, bar(page));
		const bold = bar(page).getByRole('button', { name: 'Bold' });
		await bold.click();
		await expect(field(page)).toHaveValue('ship the **new page** today');
		await expect(bold).toHaveAttribute('aria-pressed', 'true');
		await page.keyboard.press('ControlOrMeta+i');
		await expect(field(page)).toHaveValue('ship the _**new page**_ today');
		await page.keyboard.press('ControlOrMeta+z');
		await expect(field(page)).toHaveValue('ship the **new page** today');
		await page.keyboard.press('ControlOrMeta+z');
		await expect(field(page)).toHaveValue('ship the new page today');
	});
});

test.describe('formatting on a phone', () => {
	test.use({ viewport: { width: 344, height: 745 }, hasTouch: true, isMobile: true });

	test('both bars dock on the composer, with buttons a thumb hits', async ({ page }) => {
		await open(page);
		const above = async (least: number, most: number) => {
			const box = await inside(page, bar(page));
			const composer = (await page.locator('[data-journey="composer"]').boundingBox())!;
			const room = composer.y - box.y - box.height;
			expect(room).toBeGreaterThanOrEqual(least);
			expect(room).toBeLessThanOrEqual(most);
			const cut = await bar(page).evaluate((el) => (el.parentElement?.scrollWidth ?? 0) > (el.parentElement?.clientWidth ?? 0));
			expect(cut).toBe(false);
			for (const b of await bar(page).getByRole('button').all()) {
				// The drawn box is smaller while the bar grows in.
				const size = await b.evaluate((el: HTMLElement) => Math.min(el.offsetWidth, el.offsetHeight));
				expect(size).toBeGreaterThanOrEqual(44);
			}
		};
		await select(page.locator('.line.assistant .bubble blockquote strong'));
		await above(0, 24);
		// The handle of a selection down here hangs over the left end of the dock.
		expect((await bar(page).boundingBox())!.x).toBeGreaterThan(page.viewportSize()!.width / 2);
		await field(page).tap();
		await field(page).fill('ship the new page today');
		await field(page).evaluate((el: HTMLTextAreaElement) => el.setSelectionRange(9, 17));
		await expect(bar(page).getByRole('button')).toHaveCount(7);
		// Android's own menu lies in between.
		await above(30, 60);
	});
});
