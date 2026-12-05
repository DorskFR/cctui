import { describe, expect, it } from 'vitest';
import { type Machine, offlineMachine } from './machineOffline';

const row = (over: Partial<Machine> = {}): Machine => ({
	machine_id: 'm1',
	name: 'workbench',
	display_name: null,
	liveness: 'online',
	connected: true,
	...over
});

describe('offlineMachine', () => {
	const session = { machine_id: 'm1', machine_name: 'workbench' };

	it('names a machine whose daemon socket is down', () => {
		expect(offlineMachine(session, [row({ connected: false })])).toBe('workbench');
		expect(offlineMachine(session, [row({ liveness: 'offline', connected: false })])).toBe('workbench');
	});

	it('says nothing for a connected machine or one it cannot see', () => {
		expect(offlineMachine(session, [row()])).toBeNull();
		expect(offlineMachine(session, [row({ liveness: 'stale' })])).toBeNull();
		expect(offlineMachine(session, [row({ machine_id: 'm2', connected: false })])).toBeNull();
		expect(offlineMachine(session, undefined)).toBeNull();
	});

	it('falls back to the machine list name, then the id', () => {
		expect(offlineMachine({ machine_id: 'm1', machine_name: null }, [row({ connected: false, display_name: 'Desk' })])).toBe('Desk');
		expect(offlineMachine({ machine_id: 'm1', machine_name: null }, [row({ connected: false })])).toBe('workbench');
	});
});
