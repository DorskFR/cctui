// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { OAuthAccount } from '#lib/queries/index.ts';

const actions = vi.hoisted(() => ({ update: vi.fn(async () => ({})) }));
vi.mock('#lib/queries/index.ts', () => ({ useAccountActions: () => actions }));
vi.mock('#lib/features.svelte.ts', () => ({ hasFeature: () => true }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));
vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn(), goto: vi.fn() }));

const { default: IdentitySection } = await import('./IdentitySection.svelte');

const account = {
	id: 'a1',
	name: 'work',
	emoji: '🦊',
	pool_weight: 2,
	user_id: 'owner',
	providers: []
} as unknown as OAuthAccount;

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

function render(owned: boolean) {
	comp = mount(IdentitySection, { target: document.body, props: { account, owner: 'alice', owned } });
	flushSync();
}

const saveButton = () => [...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Save');

describe('IdentitySection ownership', () => {
	it('gives the owner editable name and pool weight, and the save bar once a field changes', async () => {
		render(true);
		const input = document.querySelector('input');
		expect(input).not.toBeNull();
		expect(saveButton()).toBeUndefined();
		if (!input) return;
		input.value = 'home';
		input.dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
		saveButton()?.click();
		await Promise.resolve();
		expect(actions.update).toHaveBeenCalledWith('a1', expect.objectContaining({ name: 'home' }));
	});

	it('discards the edits back to the stored identity', () => {
		render(true);
		const input = document.querySelector('input');
		if (!input) throw new Error('no name input');
		input.value = 'home';
		input.dispatchEvent(new Event('input', { bubbles: true }));
		flushSync();
		[...document.querySelectorAll('button')].find((b) => b.textContent?.trim() === 'Discard')?.click();
		flushSync();
		expect(input.value).toBe('work');
		expect(saveButton()).toBeUndefined();
	});

	it('shows a non-owner name, emoji and pool weight as plain text with no form or save', () => {
		render(false);
		expect(document.querySelector('input')).toBeNull();
		expect(saveButton()).toBeUndefined();
		const text = document.body.textContent ?? '';
		expect(document.querySelector('[data-journey="identity-name"]')?.textContent).toContain('work');
		expect(text).toContain('🦊');
		expect(text).toContain('2');
		expect(text).toContain('alice');
		expect(actions.update).not.toHaveBeenCalled();
	});
});
