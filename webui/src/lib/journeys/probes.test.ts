import { beforeEach, describe, expect, it, vi } from 'vitest';
import { QueryClient } from '@tanstack/svelte-query';
import { createProbes, isLive } from './probes';

const api = vi.hoisted(() => ({
	me: vi.fn(),
	accounts: vi.fn(),
	accountPools: vi.fn(),
	allMachines: vi.fn(),
	machines: vi.fn(),
	machineResources: vi.fn(),
	dispatchers: vi.fn(),
	sessions: vi.fn()
}));
vi.mock('#lib/queries/endpoints.ts', () => ({ endpoints: api }));

const machine = (over: Record<string, unknown> = {}) => ({
	machine_id: 'm1',
	name: 'm1',
	liveness: 'online',
	...over
});
const session = (over: Record<string, unknown> = {}) => ({
	id: 's1',
	status: 'active',
	liveness: 'active',
	...over
});

let probes: ReturnType<typeof createProbes>;

beforeEach(() => {
	for (const fn of Object.values(api)) fn.mockReset();
	api.me.mockResolvedValue({ role: 'admin', user_id: 'u1', user_name: 'admin' });
	api.accounts.mockResolvedValue([]);
	api.accountPools.mockResolvedValue([]);
	api.allMachines.mockResolvedValue([]);
	api.machines.mockResolvedValue([]);
	api.machineResources.mockResolvedValue([]);
	api.dispatchers.mockResolvedValue([]);
	api.sessions.mockResolvedValue({ sessions: [] });
	probes = createProbes(new QueryClient({ defaultOptions: { queries: { retry: false } } }));
});

describe('probes', () => {
	it('are all false on an empty instance except the admin role', async () => {
		expect(await probes['me.admin']()).toBe(true);
		expect(await probes.accounts()).toBe(false);
		expect(await probes.pools()).toBe(false);
		expect(await probes['machines.online']()).toBe(false);
		expect(await probes['machines.enrolled']()).toBe(0);
		expect(await probes.sessions()).toBe(false);
		expect(await probes['sessions.drafts']()).toBe(0);
		expect(await probes['sessions.live']()).toBe(false);
	});

	it('machines_probe_uses_a_route_non_admins_can_read', async () => {
		api.me.mockResolvedValue({ role: 'user', user_id: 'u2', user_name: 'bob' });
		api.machineResources.mockResolvedValue([machine({ liveness: 'stale' }), machine({ machine_id: 'm2' })]);
		expect(await probes['machines.online']()).toBe(true);
		expect(await probes['machines.enrolled']()).toBe(2);
		expect(api.machines).not.toHaveBeenCalled();
		expect(api.allMachines).not.toHaveBeenCalled();
	});

	it('reads the same caller-scoped list as admin', async () => {
		api.machineResources.mockResolvedValue([machine({ liveness: 'offline' })]);
		expect(await probes['machines.online']()).toBe(false);
		expect(await probes['machines.enrolled']()).toBe(1);
		expect(api.machines).not.toHaveBeenCalled();
		expect(api.allMachines).not.toHaveBeenCalled();
	});

	it('counts drafts as sessions', async () => {
		api.sessions.mockResolvedValue({ sessions: [session({ status: 'draft' })] });
		expect(await probes.sessions()).toBe(true);
		expect(await probes['sessions.drafts']()).toBe(1);
		expect(await probes['sessions.live']()).toBe(false);
	});

	it('reads live by the same rule the guide picks its session with, not the stats counter', async () => {
		api.sessions.mockResolvedValue({ sessions: [session(), session({ id: 's2', status: 'inactive', liveness: 'dead' })] });
		api.accounts.mockResolvedValue([{ id: 'a', name: 'main' }]);
		api.accountPools.mockResolvedValue([{ id: 'p', name: 'prod', members: [] }]);
		expect(await probes['sessions.live']()).toBe(true);
		expect(await probes.accounts()).toBe(true);
		expect(await probes.pools()).toBe(true);
	});

	it('re-reads state on every call instead of caching a flag', async () => {
		const qc = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 0 } } });
		probes = createProbes(qc);
		expect(await probes.accounts()).toBe(false);
		api.accounts.mockResolvedValue([{ id: 'a', name: 'main' }]);
		await qc.invalidateQueries({ queryKey: ['accounts'] });
		expect(await probes.accounts()).toBe(true);
	});
});

describe('the dispatchers probe', () => {
	it('is false with no dispatch target and true once one exists', async () => {
		expect(await probes.dispatchers()).toBe(false);
		api.dispatchers.mockResolvedValue(['k8s']);
		expect(await probes.dispatchers()).toBe(true);
	});
});

describe('isLive', () => {
	it('accepts registry sessions that still answer', () => {
		expect(isLive(session() as never)).toBe(true);
		expect(isLive(session({ status: 'new', liveness: 'stale' }) as never)).toBe(true);
		expect(isLive(session({ liveness: 'dead' }) as never)).toBe(false);
		expect(isLive(session({ status: 'draft' }) as never)).toBe(false);
		expect(isLive(session({ status: 'archived' }) as never)).toBe(false);
	});
});
