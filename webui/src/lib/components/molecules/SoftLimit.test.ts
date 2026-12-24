// @vitest-environment happy-dom
import { afterEach, describe, expect, it } from 'vitest';
import { mount, unmount } from 'svelte';
import SoftLimit from './SoftLimit.svelte';
import { USAGE_LABEL_W, USAGE_READOUT_W } from './cap-bar.logic';

let comps: ReturnType<typeof mount>[] = [];
afterEach(() => {
	for (const c of comps) unmount(c);
	comps = [];
	document.body.innerHTML = '';
});

type Props = Record<string, unknown>;
const render = (props: Props) => {
	const target = document.createElement('div');
	document.body.appendChild(target);
	comps.push(mount(SoftLimit, { target, props: { label: 'Weekly', ...props } as never }));
	const bar = target.querySelector<HTMLElement>('[data-tsu="CapBar"]');
	if (!bar) throw new Error('no CapBar');
	return bar;
};

const columns = (bar: HTMLElement) => /grid-template-columns: ([^;]+);/.exec(bar.getAttribute('style') ?? '')?.[1];

describe('SoftLimit column widths', () => {
	it('gives every window the same label and readout columns', () => {
		const soon = new Date(Date.now() + 3 * 3_600_000).toISOString();
		const bars = [
			render({ utilization: 42, resets: soon }),
			render({ utilization: null }),
			render({ usd: true, amountUsd: 12.5, capUsd: 200 }),
			render({ usd: true, amountUsd: null })
		];
		for (const bar of bars) {
			expect(columns(bar)).toBe(`${USAGE_LABEL_W} 1fr ${USAGE_READOUT_W}`);
		}
	});

	it('stacks a dense row so its track spans the full width under label and readout', () => {
		const dense = render({ utilization: 42, dense: true });
		expect(dense.classList.contains('stacked')).toBe(true);
		expect(dense.querySelector('.label')?.textContent).toBe('Weekly');
		expect(columns(dense)).toBeUndefined();

		const wide = render({ utilization: 42, dense: false });
		expect(wide.classList.contains('stacked')).toBe(false);
		expect(wide.querySelector('.label')?.textContent).toBe('Weekly');
	});
});

describe('SoftLimit cap', () => {
	it('keeps the stretch past a cap flush with the track, without an outline of its own', () => {
		for (const dense of [true, false]) {
			const bar = render({ utilization: 9, cap: 95, dense });
			expect(bar.querySelector<HTMLElement>('.handle')?.style.left).toBe('95%');
			expect(bar.style.getPropertyValue('--track-edge').trim()).toBe('transparent');
		}
	});
});

describe('SoftLimit pace', () => {
	it('marks a pace the server refuses', () => {
		for (const [paceCap, bad] of [[null, 0], [1.5, 0], [0.5, 1], [101, 1]]) {
			render({ editable: true, paceCap });
			expect(document.body.querySelectorAll('[aria-invalid="true"]').length, `${paceCap}`).toBe(bad);
			document.body.innerHTML = '';
		}
	});
});
