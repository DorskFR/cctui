import { describe, expect, it } from 'vitest';
import type { ContextItem } from '@bindings/ContextItem';
import {
	asAttached,
	asGroups,
	asItems,
	asRevisions,
	asResolved,
	asSessionContext,
	newerVersion,
	renderedAs,
	resolveParams,
	writableSpec
} from './context';

describe('resolveParams', () => {
	it('drops empty coordinates and joins sorted label ids', () => {
		expect(
			resolveParams({ machine_id: 'm1', working_dir: '  /w/repo ', labels: ['b', 'a'], adapter: 'codex' })
		).toEqual({ machine_id: 'm1', working_dir: '/w/repo', labels: 'a,b', adapter: 'codex' });
		expect(resolveParams({ machine_id: 'm1', working_dir: ' ', labels: [], adapter: '' })).toEqual({
			machine_id: 'm1'
		});
	});
	it('previews a dispatch without a machine', () => {
		expect(
			resolveParams({ machine_id: 'm1', dispatch: true, dispatcher: ' kube ', profile: '', adapter: 'codex' })
		).toEqual({ dispatch: 'true', dispatcher: 'kube', adapter: 'codex' });
	});
});

describe('response coercion', () => {
	it('turns a missing or foreign body into empty lists', () => {
		for (const body of [undefined, null, [], {}, 'nope', { rules: 3 }]) {
			expect(asResolved(body)).toEqual({ rules: [], memories: [], dropped: [], total_bytes: 0, max_bytes: 0 });
			expect(asSessionContext(body)).toEqual({ rules: [], memories: [], dropped: [] });
			expect(asAttached(body)).toEqual({ attached: [], unknown: [] });
		}
		expect(asItems({})).toEqual([]);
	});

	it('keeps well-formed items and fills in missing tags', () => {
		const item = { id: 'i1', name: 'n', title: 't' };
		expect(asItems([item, null, 'x'])).toEqual([{ ...item, tags: [] }]);
		expect(asResolved({ rules: [item], memories: [] }).rules).toHaveLength(1);
		expect(asSessionContext({ rules: [], memories: [{ id: 'm' }] }).memories).toEqual([{ id: 'm' }]);
	});
});

describe('newerVersion', () => {
	const delivered = { id: 'i1', kind: 'memory', name: 'n', title: 't', version: 2 };
	const at = (version: number) => [{ id: 'i1', version } as ContextItem];

	it('names the current version only when it moved past the delivered one', () => {
		expect(newerVersion(delivered, at(4))).toBe(4);
		expect(newerVersion(delivered, at(2))).toBeNull();
		expect(newerVersion(delivered, at(1))).toBeNull();
	});

	it('says nothing when the item is unknown or the list is not loaded', () => {
		expect(newerVersion(delivered, undefined)).toBeNull();
		expect(newerVersion(delivered, [])).toBeNull();
		expect(newerVersion({ ...delivered, id: 'gone' }, at(9))).toBeNull();
	});
});

describe('renderedAs', () => {
	it('sends the version and timestamp the card showed so a newer proposal is refused', () => {
		const item = { id: 'i1', version: 3, updated_at: '2026-11-28T01:02:03.456789Z' } as ContextItem;
		expect(renderedAs(item)).toEqual({ version: 3, updated_at: '2026-11-28T01:02:03.456789Z' });
	});
});

describe('revisions and groups coercion', () => {
	const spec = { kind: 'memory', name: 'n', title: 't', body: 'b', scope: 'user', match: { machines: [], paths: [], labels: [], adapters: [] }, tags: [], enabled: true };

	it('keeps well-formed revisions, newest first', () => {
		const rows = [
			{ version: 1, spec, by_session: null, created_at: '2026-11-01T00:00:00Z' },
			{ version: 3, spec, by_session: 's-1', created_at: '2026-11-03T00:00:00Z' },
			{ version: 2 },
			null
		];
		expect(asRevisions(rows).map((r) => r.version)).toEqual([3, 1]);
		expect(asRevisions({ nope: 1 })).toEqual([]);
	});

	it('keeps groups with an id, members always a list, sorted by name', () => {
		const groups = asGroups([
			{ id: 'g2', name: 'Workers', machine_ids: ['box-a'] },
			{ id: 'g1', name: 'Personal' },
			{ name: 'no id' }
		]);
		expect(groups.map((g) => [g.id, g.machine_ids])).toEqual([
			['g1', []],
			['g2', ['box-a']]
		]);
		expect(asGroups(undefined)).toEqual([]);
	});

	it('never writes the server-resolved group members back', () => {
		const out = writableSpec({ ...spec, match: { ...spec.match, groups: ['g1'], group_machines: ['box-a'] } });
		expect(out.match).toEqual({ ...spec.match, groups: ['g1'] });
	});
});
