// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import PermissionCard from './PermissionCard.svelte';
import { settle } from './conversation/answerGuard';

const flush = () => new Promise((r) => setTimeout(r, 0));

settle.ms = 0;
let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const base = {
	type: 'permission_request',
	session_id: 's1',
	request_id: 'call-1',
	tool_name: 'read',
	description: 'read',
	input_preview: '{"path":"."}'
};

async function render(req: object) {
	const onrespond = vi.fn();
	comp = mount(PermissionCard, { target: document.body, props: { req, onrespond } as never });
	await flush();
	return onrespond;
}

const buttons = () => [...document.querySelectorAll<HTMLButtonElement>('button')];

describe('PermissionCard', () => {
	it('keeps the two buttons for a native harness', async () => {
		const onrespond = await render(base);
		expect(buttons().map((b) => b.textContent?.trim())).toEqual(['Deny', 'Allow']);
		buttons()[1].click();
		expect(onrespond).toHaveBeenCalledWith('call-1', true);
	});

	it("renders the agent's own options in order", async () => {
		await render({
			...base,
			options: [
				{ option_id: 'a-always', name: 'Always allow', kind: 'allow_always' },
				{ option_id: 'a-once', name: 'Allow once', kind: 'allow_once' },
				{ option_id: 'r-once', name: 'Reject', kind: 'reject_once' },
				{ option_id: 'r-always', name: '', kind: 'reject_always' }
			]
		});
		expect(buttons().map((b) => b.textContent?.trim())).toEqual([
			'Always allow',
			'Allow once',
			'Reject',
			'reject_always'
		]);
	});

	it('answers with the picked option id and its polarity', async () => {
		const onrespond = await render({
			...base,
			options: [
				{ option_id: 'a-always', name: 'Always allow', kind: 'allow_always' },
				{ option_id: 'r-once', name: 'Reject', kind: 'reject_once' }
			]
		});
		buttons()[0].click();
		expect(onrespond).toHaveBeenLastCalledWith('call-1', true, 'a-always');
		buttons()[1].click();
		expect(onrespond).toHaveBeenLastCalledWith('call-1', false, 'r-once');
	});
});

describe('a press on Allow', () => {
	const allow = () => buttons().find((b) => b.textContent?.trim() === 'Allow') as HTMLButtonElement;
	const deny = () => buttons().find((b) => b.textContent?.trim() === 'Deny') as HTMLButtonElement;

	it('answers nothing right after a card came or went', async () => {
		settle.ms = 600;
		let now = performance.now();
		const clock = vi.spyOn(performance, 'now').mockImplementation(() => now);
		try {
			const onrespond = await render(base);
			allow().click();
			deny().click();
			expect(onrespond, 'the press was meant for the card before').not.toHaveBeenCalled();
			now += 601;

			const above = mount(PermissionCard, {
				target: document.body,
				props: { req: { ...base, request_id: 'call-0' }, onrespond: vi.fn() } as never
			});
			await flush();
			now += 601;
			unmount(above);
			allow().click();
			expect(onrespond, 'the card above was answered and this one moved up').not.toHaveBeenCalled();
			now += 601;
			allow().click();
			expect(onrespond).toHaveBeenCalledExactlyOnceWith('call-1', true);
		} finally {
			clock.mockRestore();
			settle.ms = 0;
		}
	});

	it('opens the text first while a part of it is hidden; Deny needs no reading', async () => {
		const onrespond = await render(base);
		const text = document.querySelector('pre') as HTMLElement;
		const height = vi.spyOn(text, 'scrollHeight', 'get').mockReturnValue(900);
		allow().click();
		await flush();
		expect(onrespond).not.toHaveBeenCalled();
		expect(text.classList.contains('whole')).toBe(true);
		height.mockReturnValue(0);
		allow().click();
		expect(onrespond).toHaveBeenCalledWith('call-1', true);
		height.mockReturnValue(900);
		deny().click();
		expect(onrespond).toHaveBeenLastCalledWith('call-1', false);
	});
});

describe('PermissionCard emphasis', () => {
	const cls = () => buttons().map((b) => b.className);

	it('makes Allow the one primary and Deny a ghost on a native harness', async () => {
		await render(base);
		const [deny, allow] = cls();
		expect(deny).toContain('btn-ghost');
		expect(deny).not.toContain('btn-danger');
		expect(allow).toContain('btn-primary');
	});

	it('maps ACP options to once primary, always outlined and reject ghost, none red', async () => {
		await render({
			...base,
			options: [
				{ option_id: 'a-always', name: 'Always allow', kind: 'allow_always' },
				{ option_id: 'a-once', name: 'Allow once', kind: 'allow_once' },
				{ option_id: 'r-once', name: 'Reject', kind: 'reject_once' },
				{ option_id: 'r-always', name: 'Never', kind: 'reject_always' }
			]
		});
		const [always, once, reject, never] = cls();
		expect(once).toContain('btn-primary');
		expect(always).not.toMatch(/btn-(primary|ghost|danger)/);
		expect(reject).toContain('btn-ghost');
		expect(never).toContain('btn-ghost');
		expect(cls().filter((c) => c.includes('btn-primary'))).toHaveLength(1);
		expect(cls().some((c) => c.includes('btn-danger'))).toBe(false);
	});

	it('promotes the first allow when the agent offers no allow-once', async () => {
		await render({
			...base,
			options: [
				{ option_id: 'r-once', name: 'Reject', kind: 'reject_once' },
				{ option_id: 'a-always', name: 'Always allow', kind: 'allow_always' }
			]
		});
		expect(cls()[1]).toContain('btn-primary');
	});
});
