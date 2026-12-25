// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { m } from '#lib/paraglide/messages.js';

const revokeOwnMachine = vi.hoisted(() => vi.fn(async (_id: string) => {}));
const toasts = vi.hoisted(() => ({ ok: vi.fn(), error: vi.fn() }));
vi.mock('#lib/queries/index.ts', () => {
	const seen = '2026-01-01T00:00:00Z';
	const other = { machine_id: 'm2', display_name: 'laptop' };
	const row = { name: 'old-laptop', display_name: null, liveness: 'offline', last_seen_at: seen };
	return {
		useMe: () => ({ data: { user_id: 'u1' } }),
		useAllMachines: () => ({ data: [{ ...row, id: 'm1', user_id: 'u1', revoked_at: null }] }),
		useMachineResources: () => ({ data: [{ ...row, machine_id: 'm1' }, { ...row, ...other }] }),
		useSessions: () => ({
			data: { sessions: [{ machine_id: 'm1', status: 'active' }, { machine_id: 'm2', status: 'active' }] }
		}),
		useUserActions: () => ({ revokeOwnMachine })
	};
});
vi.mock('#lib/toast.svelte.ts', () => ({ toasts }));
vi.mock('./MachineAdaptersGroup.svelte', async () => ({
	default: (await import('./panel.stub.svelte')).default
}));

globalThis.ResizeObserver ??= class {
	observe() {}
	unobserve() {}
	disconnect() {}
} as unknown as typeof ResizeObserver;

const { default: MachinesSection } = await import('./MachinesSection.svelte');

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
	vi.clearAllMocks();
});
const render = (isAdmin: boolean) => {
	comp = mount(MachinesSection, { target: document.body, props: { isAdmin } });
	flushSync();
};
const revokeButton = () =>
	document.querySelector<HTMLButtonElement>(`button[aria-label="${m.users_revoke()}: old-laptop"]`);
const confirm = async () => {
	revokeButton()?.click();
	const find = () =>
		[...document.querySelectorAll<HTMLButtonElement>('dialog[open] button')].find(
			(b) => b.textContent?.trim() === m.users_revoke()
		);
	await vi.waitFor(() => expect(find()).toBeDefined());
	expect(revokeOwnMachine).not.toHaveBeenCalled();
	find()?.click();
};

describe('MachinesSection', () => {
	it('revokes a machine of a person who is no admin, after a confirm', async () => {
		render(false);
		await confirm();
		await vi.waitFor(() => expect(revokeOwnMachine).toHaveBeenCalledWith('m1'));
		expect(toasts.error).not.toHaveBeenCalled();
	});

	it('says how many sessions end with it, and that the computer has a newer entry', async () => {
		render(false);
		revokeButton()?.click();
		const text = () => document.querySelector('dialog[open]')?.textContent ?? '';
		await vi.waitFor(() => expect(text()).toContain(m.users_confirm_revoke_machine()));
		expect(text()).toContain(m.users_confirm_revoke_machine_running({ count: 1 }));
		expect(text()).toContain(m.users_confirm_revoke_machine_again());
	});

	it('says why the server refused', async () => {
		revokeOwnMachine.mockRejectedValueOnce(new Error('refused'));
		render(false);
		await confirm();
		await vi.waitFor(() => expect(toasts.error).toHaveBeenCalledWith('refused'));
	});

	it('leaves an admin to the Users page', () => {
		render(true);
		expect(document.body.textContent).toContain('old-laptop');
		expect(revokeButton()).toBeNull();
	});
});
