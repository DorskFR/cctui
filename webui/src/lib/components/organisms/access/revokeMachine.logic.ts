import type { SessionListItem } from '@bindings/SessionListItem';
import { m } from '#lib/paraglide/messages.js';

type Listed = Pick<SessionListItem, 'machine_id' | 'status' | 'end_reason'>;

/** Sessions that run on the machine, or did when it was last heard from. */
export const runningOn = (sessions: readonly Listed[] | undefined, machineId: string): number =>
	(sessions ?? []).filter(
		(s) =>
			s.machine_id === machineId &&
			(s.status === 'active' ||
				s.status === 'new' ||
				s.end_reason === 'daemon_lost' ||
				s.end_reason === 'machine_offline')
	).length;

/** Whether another live entry has the same name: enrolling a computer again makes a new one. */
export function enrolledAgain(machines: readonly { id: string; name: string }[], machineId: string): boolean {
	const name = machines.find((mc) => mc.id === machineId)?.name;
	return name !== undefined && machines.some((mc) => mc.id !== machineId && mc.name === name);
}

export function revokeWarning(running: number, again: boolean): string {
	const parts = [m.users_confirm_revoke_machine()];
	if (running > 0) parts.push(m.users_confirm_revoke_machine_running({ count: running }));
	if (again) parts.push(m.users_confirm_revoke_machine_again());
	return parts.join(' ');
}
