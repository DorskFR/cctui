// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, unmount } from 'svelte';
import TrustCard from './TrustCard.svelte';
import { settle } from './conversation/answerGuard';
import { isTrustRequest, trustCwd, WORKSPACE_TRUST_TOOL } from './trustCard.ts';
import { m } from '#lib/paraglide/messages.js';

const flush = () => new Promise((r) => setTimeout(r, 0));

settle.ms = 0;
let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const req = {
	session_id: 's1',
	request_id: 's1#perm1',
	tool_name: WORKSPACE_TRUST_TOOL,
	description: WORKSPACE_TRUST_TOOL,
	input_preview: '{"cwd":"/home/alice/widgets"}',
	options: [
		{ option_id: 'trust', name: 'Trust', kind: 'allow_once' },
		{ option_id: 'cancel', name: 'Cancel', kind: 'reject_once' }
	]
};

async function render(over: object = {}, onopenterminal?: () => void) {
	const onrespond = vi.fn();
	comp = mount(TrustCard, {
		target: document.body,
		props: { req: { ...req, ...over }, onrespond, onopenterminal } as never
	});
	await flush();
	return onrespond;
}

const card = () => document.querySelector('[data-testid="trust-card"]') as HTMLElement;
const button = (label: string, scope: ParentNode = card()) =>
	[...scope.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent?.trim() === label);

describe('trustCard logic', () => {
	it('recognises only the trust tool', () => {
		expect(isTrustRequest(req)).toBe(true);
		expect(isTrustRequest({ tool_name: 'Bash' })).toBe(false);
	});

	it('reads the cwd from the input preview', () => {
		expect(trustCwd(req)).toBe('/home/alice/widgets');
		expect(trustCwd({ input_preview: '{"cwd":""}' })).toBeNull();
		expect(trustCwd({ input_preview: '{"cwd":' })).toBeNull();
		expect(trustCwd({ input_preview: '' })).toBeNull();
	});
});

describe('TrustCard', () => {
	it('names the folder in code and offers Trust and Cancel', async () => {
		await render();
		expect(card().textContent).toContain(m.trust_question({ cwd: '/home/alice/widgets' }));
		const code = [...card().querySelectorAll('code, [data-tsu="Text"]')].find(
			(e) => e.textContent === '/home/alice/widgets'
		);
		expect(code).toBeTruthy();
		expect(button(m.trust_accept())).toBeTruthy();
		expect(button(m.common_cancel())).toBeTruthy();
		expect(button(m.trust_open_terminal())).toBeUndefined();
	});

	it('Trust answers allow with the trust option, once', async () => {
		const onrespond = await render();
		button(m.trust_accept())?.click();
		await flush();
		expect(onrespond).toHaveBeenCalledWith('s1#perm1', true, 'trust');
		expect(button(m.trust_accept())?.disabled).toBe(true);
	});

	it('can be answered again when the answer was not sent', async () => {
		const onrespond = await render();
		onrespond.mockReturnValueOnce(false);
		button(m.trust_accept())?.click();
		await flush();
		expect(button(m.trust_accept())?.disabled).toBe(false);
		button(m.trust_accept())?.click();
		await flush();
		expect(onrespond).toHaveBeenCalledTimes(2);
		expect(button(m.trust_accept())?.disabled).toBe(true);
	});

	it('Cancel stops the session only after the confirm', async () => {
		const onrespond = await render();
		button(m.common_cancel())?.click();
		await vi.waitFor(() => expect(document.querySelector('dialog[open]')).toBeTruthy());
		expect(onrespond).not.toHaveBeenCalled();
		const dialog = document.querySelector('dialog[open]') as HTMLElement;
		button(m.trust_cancel_confirm(), dialog)?.click();
		await flush();
		expect(onrespond).toHaveBeenCalledWith('s1#perm1', false, 'cancel');
	});

	it('says that a Yes covers the whole repository, and only then', async () => {
		await render();
		expect(card().textContent).not.toContain(m.trust_covers_repository());
		if (comp) unmount(comp);
		await render({ input_preview: '{"cwd":"/home/alice/widgets","covers":"repository"}' });
		expect(card().textContent).toContain(m.trust_covers_repository());
	});

	it('falls back to a generic question without a cwd', async () => {
		await render({ input_preview: '' });
		expect(card().textContent).toContain(m.trust_question_unknown());
	});

	it('links the terminal view when one is available', async () => {
		const open = vi.fn();
		await render({}, open);
		button(m.trust_open_terminal())?.click();
		expect(open).toHaveBeenCalledOnce();
	});
});
