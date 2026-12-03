import type { MachineResourcesRow } from '@bindings/MachineResourcesRow';
import type { SessionListItem } from '@bindings/SessionListItem';
import { fsLiveness } from '../spawn/cwdGitInfo';

export type Machine = Pick<MachineResourcesRow, 'machine_id' | 'name' | 'display_name' | 'liveness' | 'connected'>;

/** The session's machine name when its daemon is known to be offline, else null. */
export function offlineMachine(
	session: Pick<SessionListItem, 'machine_id' | 'machine_name'>,
	machines: readonly Machine[] | undefined
): string | null {
	const row = machines?.find((r) => r.machine_id === session.machine_id);
	if (fsLiveness(row) !== 'offline') return null;
	return session.machine_name || row?.display_name || row?.name || session.machine_id.slice(0, 8);
}
