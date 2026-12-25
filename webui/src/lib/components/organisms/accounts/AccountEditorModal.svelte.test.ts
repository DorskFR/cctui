// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { OAuthAccount } from '#lib/queries/index.ts';

const actions = vi.hoisted(() => ({
	oauthStart: vi.fn(async (_provider: string, _userId?: string, _accountId?: string) => ({
		nonce: 'n-1',
		authorize_url: 'https://claude.ai/oauth/authorize'
	}))
}));
vi.mock('#lib/queries/index.ts', () => ({ useAccountActions: () => actions }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: { ok: vi.fn(), error: vi.fn() } }));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));

import AccountEditorModal from './AccountEditorModal.svelte';
import { m } from '#lib/paraglide/messages.js';

const activeUsers = [
	{ id: 'u-first', name: 'first' },
	{ id: 'u-other', name: 'other' },
	{ id: 'u-self', name: 'self' }
];
const others = { id: 'a1', name: 'work', user_id: 'u-other', providers: [] } as unknown as OAuthAccount;

type Editor = { openCreate(): void; openAddProvider(a: OAuthAccount): void };
let comp: ReturnType<typeof mount> | null = null;
beforeEach(() => {
	vi.spyOn(window, 'open').mockReturnValue(null);
});
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});

function render(selfId: string | null): Editor {
	comp = mount(AccountEditorModal, {
		target: document.body,
		props: { rows: [others], isAdmin: true, activeUsers, selfId }
	});
	flushSync();
	return comp as unknown as Editor;
}

/** Signs in from the "New account" form and returns the owner it was started for. */
async function ownerOfNewAccount(editor: Editor) {
	editor.openCreate();
	flushSync();
	[...document.querySelectorAll('button')]
		.find((b) => b.textContent?.trim() === m.accounts_signin_claude())!
		.click();
	await vi.waitFor(() => expect(actions.oauthStart).toHaveBeenCalledOnce());
	return actions.oauthStart.mock.calls[0][1];
}

describe('AccountEditorModal owner of a new account', () => {
	it('is the signed-in admin', async () => {
		expect(await ownerOfNewAccount(render('u-self'))).toBe('u-self');
	});

	it('is not the owner of the account edited before', async () => {
		const editor = render('u-self');
		editor.openAddProvider(others);
		flushSync();
		expect(await ownerOfNewAccount(editor)).toBe('u-self');
	});

	it('is the first user for an admin token without a user', async () => {
		expect(await ownerOfNewAccount(render(null))).toBe('u-first');
	});
});
