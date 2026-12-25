// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import AppliesToTab from './AppliesToTab.svelte';
import TargetBand from './TargetBand.svelte';
import { emptyMatch } from './context.logic';

let comp: ReturnType<typeof mount> | null = null;
afterEach(() => {
	if (comp) unmount(comp);
	comp = null;
	document.body.innerHTML = '';
});

const machine = (id: string, name: string) => ({ id, owner: 'alice', name, online: true });

function chipState(button: Element | null | undefined) {
	if (!button) throw new Error('chip not rendered');
	return { pressed: button.getAttribute('aria-pressed'), checks: button.querySelectorAll('svg').length };
}

describe('Applies-to chips', () => {
	function render() {
		comp = mount(AppliesToTab, {
			target: document.body,
			props: {
				match: { ...emptyMatch(), groups: ['g-workers'], adapters: ['claude-code'] },
				kind: 'rule',
				owner: 'alice',
				world: { me: 'alice', machines: [], groups: [] },
				isAdmin: false,
				groups: [
					{ id: 'g-workers', name: 'workers', kind: 'group' as const },
					{ id: 'g-personal', name: 'personal', kind: 'group' as const }
				],
				owners: [],
				labels: [],
				harnesses: [
					{ id: 'claude-code', label: 'Claude Code' },
					{ id: 'codex', label: 'Codex' }
				],
				showMachines: true,
				showLabels: false
			}
		});
		flushSync();
	}
	const chip = (id: string) => document.querySelector(`[data-applies] [data-chip="${id}"]`);

	it('marks the picked targets and harnesses with a check', () => {
		render();
		expect(chipState(chip('g-workers'))).toEqual({ pressed: 'true', checks: 1 });
		expect(chipState(chip('g-personal'))).toEqual({ pressed: 'false', checks: 0 });
		expect(chipState(chip('claude-code'))).toEqual({ pressed: 'true', checks: 1 });
		expect(chipState(chip('codex'))).toEqual({ pressed: 'false', checks: 0 });
	});

	it('checks a chip once it is picked', () => {
		render();
		(chip('g-personal') as HTMLButtonElement).click();
		flushSync();
		expect(chipState(chip('g-personal'))).toEqual({ pressed: 'true', checks: 1 });
	});
});

describe('group band member chips', () => {
	it('marks the members with a check and toggles a machine in', () => {
		const onmembers = vi.fn(async () => true);
		comp = mount(TargetBand, {
			target: document.body,
			props: {
				kind: 'usergroup' as const,
				name: 'workers',
				members: ['m-1'],
				candidates: [machine('m-1', 'box-a'), machine('m-2', 'box-b')],
				applied: [],
				owner: 'yours',
				online: true,
				inGroups: [],
				machineName: (id: string) => id,
				onrename: async () => true,
				onmembers,
				ondelete: async () => true
			}
		});
		flushSync();
		const chips = [...document.querySelectorAll('[data-band] .chips button[aria-pressed]')];
		expect(chips.map((c) => c.textContent?.trim())).toEqual(['box-a', 'box-b']);
		expect(chips.map(chipState)).toEqual([
			{ pressed: 'true', checks: 1 },
			{ pressed: 'false', checks: 0 }
		]);
		(chips[1] as HTMLButtonElement).click();
		expect(onmembers).toHaveBeenCalledWith(['m-1', 'm-2']);
	});
});
