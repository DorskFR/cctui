// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { OAuthAccount } from '#lib/queries/index.ts';
import ToolPolicySection from './ToolPolicySection.svelte';

const put = vi.fn();
let stored: unknown;

vi.mock('$app/navigation', () => ({ goto: vi.fn(), beforeNavigate: vi.fn() }));
vi.mock('#lib/queries/index.ts', () => ({
	useToolPolicy: () => ({
		get data() {
			return stored;
		}
	}),
	useToolPolicyActions: () => ({ put })
}));

let component: ReturnType<typeof mount> | undefined;
afterEach(async () => {
	if (component) await unmount(component);
	component = undefined;
	document.body.replaceChildren();
	put.mockReset();
});

function editTerms(): HTMLButtonElement {
	component = mount(ToolPolicySection, {
		target: document.body,
		props: { account: { id: 'a1', name: 'work' } as OAuthAccount, part: 'guard' }
	});
	flushSync();
	const terms = document.querySelector('textarea');
	if (!terms) throw new Error('no words field');
	terms.value = 'acme';
	terms.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
	const save = [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Save');
	if (!save) throw new Error('no save button');
	return save;
}

const POLICY = { terms: [], patterns: [], protected_owners: [], exempt_roots: [] };

describe('saving the words of an account', () => {
	it('waits until the stored hook rules are here', () => {
		stored = undefined;
		expect(editTerms().disabled).toBe(true);
	});

	it('sends the stored hook rules along', async () => {
		const hooks = [{ event: 'Stop', tool: 'any', command: 'make check', timeout_secs: 60 }];
		stored = { ...POLICY, hooks };
		put.mockResolvedValue(stored);
		editTerms().click();
		await vi.waitFor(() => expect(put).toHaveBeenCalledTimes(1));
		expect(put.mock.calls[0][1].hooks).toHaveLength(1);
		expect(put.mock.calls[0][1].hooks[0].command).toBe('make check');
	});
});
