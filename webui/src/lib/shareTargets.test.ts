// @vitest-environment happy-dom
import type { SessionListItem } from '@bindings/SessionListItem';
import { beforeEach, describe, expect, it } from 'vitest';
import { recentSessions, rememberSession, shareTargets } from './shareTargets';

const session = (id: string, more: Partial<SessionListItem> = {}) =>
	({ id, name: id.toUpperCase(), status: 'active', pinned: false, parent_id: null, ...more }) as SessionListItem;
const at = (day: number) => ({ last_message_at: `2026-01-0${day}T00:00:00Z` });
const ids = (sessions: SessionListItem[], recent: string[] = []) => shareTargets(sessions, recent).map((t) => t.id);

describe('share targets', () => {
	beforeEach(() => localStorage.clear());

	it('puts pinned sessions first, then the last opened, then the latest activity', () => {
		const all = [session('old', at(1)), session('busy', at(5)), session('used', at(2)), session('star', { ...at(1), pinned: true })];
		expect(ids(all, ['used'])).toEqual(['star', 'used', 'busy', 'old']);
	});

	it('keeps room for the last opened among many pinned ones', () => {
		const pinned = [1, 2, 3, 4, 5, 6, 7, 8, 9].map((n) => session(`p${n}`, { ...at(n), pinned: true }));
		const got = ids([...pinned, session('used')], ['used']);
		expect(got).toEqual(['p9', 'p8', 'p7', 'p6', 'used', 'p5', 'p4', 'p3']);
	});

	it('leaves out what takes no message', () => {
		const all = [
			session('child', { parent_id: 'x' }),
			session('gone', { status: 'archived' }),
			session('draft', { status: 'draft' }),
			session('queued', { status: 'queued' }),
			session('hidden', { hidden: true }),
			session('ok')
		];
		expect(ids(all, ['gone', 'child'])).toEqual(['ok']);
	});

	it('offers follow-ups, forks and detached sessions: they are sessions of their own', () => {
		const linked = ['followup', 'fork', 'detached'].map((relation) =>
			session(relation, { parent_id: 'x', metadata: { relation } })
		);
		expect(ids(linked)).toEqual(['followup', 'fork', 'detached']);
	});

	it('remembers opened sessions, newest first, each once', () => {
		for (const id of ['a', 'b', 'a']) rememberSession(id);
		expect(recentSessions()).toEqual(['a', 'b']);
	});
});
