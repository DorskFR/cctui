// Room client: the REST calls plus the pure helpers the picker and the card
// badge share. A room is a field on a session plus a permission boundary, so
// there is no timeline or composer here — `CctuiRoom` is the only broadcast, and
// it is an agent-side tool.
import { api } from './api';

export interface RoomMember {
	session_id: string;
	name: string | null;
	adapter: string | null;
	machine: string | null;
	state: 'live' | 'ended' | 'archived';
	/** A session on another cctui, linked through cctuiverse. */
	remote?: boolean;
}

export interface Room {
	id: string;
	name: string;
	archived: boolean;
	/** Sessions the room may hold; archived ones do not count. */
	max_members: number;
	members: RoomMember[];
}

export const listRooms = () => api.get<{ rooms: Room[] }>('/rooms').then((r) => r.rooms);

export const renameRoom = (id: string, name: string) => api.patch<Room>(`/rooms/${id}`, { name });

/** The PATCH reply when archiving: the room, plus what the cascade did. */
export interface RoomArchiveResult extends Room {
	archived_sessions: number;
	skipped_pinned: number;
}

export const setRoomArchived = (id: string, archived: boolean) =>
	api.patch<RoomArchiveResult>(`/rooms/${id}`, { archived });

export const deleteRoom = (id: string) => api.del<void>(`/rooms/${id}`);

/** Put a session in an existing room; with `add` it stays in its others too. */
export const setSessionRoom = (sessionId: string, roomId: string, add = false) =>
	api.put<{ room_id: string; name: string }>(`/sessions/${sessionId}/room`, { room_id: roomId, add });

/** Put a session in a room named `name`, creating it if it does not exist. */
export const setSessionRoomByName = (sessionId: string, name: string) =>
	api.put<{ room_id: string; name: string }>(`/sessions/${sessionId}/room`, { name });

/** Out of `roomId`, or of every room without one. */
export const clearSessionRoom = (sessionId: string, roomId?: string) =>
	api.del<void>(`/sessions/${sessionId}/room${roomId ? `?room_id=${encodeURIComponent(roomId)}` : ''}`);

// --- pure helpers ---

const has = (room: Room, session: string) => room.members.some((mem) => mem.session_id === session);

/** The live rooms a session is in. */
export const roomsOf = (all: Room[], session: string): Room[] =>
	all.filter((r) => !r.archived && has(r, session));

/** Sessions a post to the room would start a turn in. */
export const postReaches = (room: Room): number => room.members.filter((mem) => mem.state === 'live').length;

/**
 * Sessions archiving this room would archive: everything in it that is not
 * already archived nor also in another live room. An `ended` session still has a row to flag and a token to
 * revoke, so it counts; a pinned one is skipped server-side, which the reported
 * `skipped_pinned` surfaces after the fact rather than guessing here.
 */
export const archivableMembers = (room: Room, all: Room[] = []): RoomMember[] =>
	room.members.filter(
		(mem) =>
			mem.state !== 'archived' &&
			!mem.remote &&
			!roomsOf(all, mem.session_id).some((r) => r.id !== room.id)
	);

export const remoteMembers = (room: Room): RoomMember[] => room.members.filter((mem) => mem.remote);

/** Live rooms, newest first, for the picker. */
export const pickable = (all: Room[]): Room[] => all.filter((r) => !r.archived);

/**
 * Whether `name` would land in an existing room rather than create one. The
 * server matches case-insensitively, so the picker must too or it offers
 * "create" for a name that will silently reuse.
 */
export function matchByName(all: Room[], name: string): Room | undefined {
	const want = name.trim().toLowerCase();
	if (!want) return undefined;
	return all.find((r) => r.name.trim().toLowerCase() === want);
}

/** Whether typing `name` should offer a create row. */
export function canCreate(all: Room[], name: string): boolean {
	return name.trim().length > 0 && !matchByName(all, name);
}
