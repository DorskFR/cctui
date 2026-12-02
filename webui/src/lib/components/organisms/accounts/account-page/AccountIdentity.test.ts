// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { OAuthAccount } from '#lib/queries/index.ts';

const actions = vi.hoisted(() => ({ update: vi.fn(async () => ({})) }));
vi.mock('#lib/queries/index.ts', () => ({ useAccountActions: () => actions }));
vi.mock('#lib/features.svelte.ts', () => ({ hasFeature: () => true }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));
vi.mock('$app/navigation', () => ({ beforeNavigate: vi.fn(), goto: vi.fn() }));

const { default: AccountIdentity } = await import('./AccountIdentity.svelte');

const account = {
	id: 'a1',
	name: 'work',
	emoji: '🦊',
	pool_weight: 1,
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

function render() {
	comp = mount(AccountIdentity, { target: document.body, props: { account, owner: 'alice', owned: true } });
	flushSync();
}

const pencil = () => document.querySelector<HTMLButtonElement>('button[aria-label="Edit name and emoji"]');
const nameInput = () => document.querySelector<HTMLInputElement>('input');
const openDialog = () => document.querySelector('dialog[open]');
const dialogButton = (label: string) =>
	[...(openDialog()?.querySelectorAll('button') ?? [])].find((b) => b.textContent?.trim() === label);

function toggle() {
	pencil()?.click();
	flushSync();
}

function typeName(value: string) {
	const input = nameInput();
	if (!input) throw new Error('no name input');
	input.value = value;
	input.dispatchEvent(new Event('input', { bubbles: true }));
	flushSync();
}

describe('AccountIdentity pencil', () => {
	it('opens and closes the form freely while nothing is edited', () => {
		render();
		toggle();
		expect(nameInput()).not.toBeNull();
		toggle();
		expect(nameInput()).toBeNull();
		expect(openDialog()).toBeNull();
	});

	it('asks before closing over unsaved edits, and Keep editing keeps them', () => {
		render();
		toggle();
		typeName('home');
		toggle();
		expect(openDialog()?.textContent).toContain('Discard unsaved changes?');
		expect(nameInput()?.value).toBe('home');

		dialogButton('Keep editing')?.click();
		flushSync();
		expect(openDialog()).toBeNull();
		expect(nameInput()?.value).toBe('home');
		expect(document.querySelector('[data-journey="save-bar"]')).not.toBeNull();
	});

	it('Discard closes the form and drops the edits', () => {
		render();
		toggle();
		typeName('home');
		toggle();
		dialogButton('Discard')?.click();
		flushSync();
		expect(nameInput()).toBeNull();
		expect(actions.update).not.toHaveBeenCalled();

		toggle();
		expect(nameInput()?.value).toBe('work');
	});
});
