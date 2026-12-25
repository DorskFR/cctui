import { describe, expect, it } from 'vitest';
import { enrolledAgain, revokeWarning, runningOn } from './revokeMachine.logic';
import { m } from '#lib/paraglide/messages.js';

type Listed = NonNullable<Parameters<typeof runningOn>[0]>[number];
const on = (machine_id: string, status: Listed['status'], end_reason?: Listed['end_reason']): Listed => ({
	machine_id,
	status,
	end_reason
});

describe('runningOn', () => {
	it('counts what runs there, or ran when the machine was lost', () => {
		const sessions = [
			on('laptop', 'active'),
			on('laptop', 'new'),
			on('laptop', 'inactive', 'daemon_lost'),
			on('laptop', 'inactive', 'machine_offline'),
			on('laptop', 'inactive', 'completed'),
			on('laptop', 'draft'),
			on('desk', 'active')
		];
		expect(runningOn(sessions, 'laptop')).toBe(4);
		expect(runningOn(undefined, 'laptop')).toBe(0);
	});
});

it('sees that a computer was enrolled again by its name', () => {
	const rows = [
		{ id: 'old', name: 'laptop' },
		{ id: 'new', name: 'laptop' },
		{ id: 'desk', name: 'desk' }
	];
	expect(enrolledAgain(rows, 'old')).toBe(true);
	expect(enrolledAgain(rows, 'desk')).toBe(false);
	expect(enrolledAgain(rows, 'gone')).toBe(false);
});

it('names the number and the second entry only when there is one', () => {
	expect(revokeWarning(0, false)).toBe(m.users_confirm_revoke_machine());
	const full = revokeWarning(3, true);
	expect(full).toContain(m.users_confirm_revoke_machine_running({ count: 3 }));
	expect(full).toContain('3');
	expect(full).toContain(m.users_confirm_revoke_machine_again());
});
