import { describe, expect, it, vi } from 'vitest';
import card from '../SessionCard.svelte?raw';
import badges from './Badges.svelte?raw';
import compactRow from './CompactRow.svelte?raw';
import detailedCard from './DetailedCard.svelte?raw';
import draftActions from './DraftActions.svelte?raw';
import footer from './Footer.svelte?raw';
import gutter from './Gutter.svelte?raw';
import lead from './Lead.svelte?raw';
import queuedSpawn from './QueuedSpawn.svelte?raw';
import readout from './Readout.svelte?raw';
import { SwipeGesture } from './swipe.svelte';

const rowParts: Record<string, string> = {
	Badges: badges,
	CompactRow: compactRow,
	DetailedCard: detailedCard,
	DraftActions: draftActions,
	Footer: footer,
	Gutter: gutter,
	Lead: lead,
	QueuedSpawn: queuedSpawn,
	Readout: readout
};

const declaresPanYOnEveryNode = (src: string) =>
	/(^|[\s}])\*\s*\{[^}]*touch-action:\s*pan-y\s*;/.test(src.slice(src.indexOf('<style>')));

function ev(x: number, y: number, over: Partial<PointerEvent> = {}): PointerEvent {
	return {
		pointerType: 'touch',
		pointerId: 1,
		clientX: x,
		clientY: y,
		currentTarget: { offsetWidth: 400, setPointerCapture: vi.fn() },
		...over
	} as unknown as PointerEvent;
}

function gesture(enabled = () => true) {
	const commit = vi.fn();
	return { swipe: new SwipeGesture(enabled, commit), commit };
}

describe('session row swipe zone', () => {
	it('declares pan-y on every element SessionCard and its row parts render', () => {
		for (const [file, src] of Object.entries({ SessionCard: card, ...rowParts })) {
			expect(declaresPanYOnEveryNode(src), file).toBe(true);
		}
	});

	it('puts pan-y on the card itself', () => {
		expect(card).toContain("'touch-action: pan-y'");
	});
});

describe('SwipeGesture', () => {
	it('arms on a sideways drag and commits past 40% of the row', () => {
		const { swipe, commit } = gesture();
		swipe.start(ev(380, 20));
		swipe.move(ev(360, 22));
		expect(swipe.active).toBe(true);
		swipe.move(ev(200, 24));
		expect(swipe.x).toBe(-180);
		expect(swipe.progress).toBe(1);
		swipe.end();
		expect(commit).toHaveBeenCalledOnce();
		expect(swipe.consumeClick()).toBe(true);
	});

	it('springs back short of the threshold', () => {
		const { swipe, commit } = gesture();
		swipe.start(ev(380, 20));
		swipe.move(ev(300, 20));
		swipe.end();
		expect(commit).not.toHaveBeenCalled();
		expect(swipe.x).toBe(0);
	});

	it('leaves a vertical drag to the scroller', () => {
		const { swipe, commit } = gesture();
		swipe.start(ev(200, 20));
		swipe.move(ev(185, 70));
		swipe.move(ev(40, 72));
		expect(swipe.active).toBe(false);
		expect(swipe.x).toBe(0);
		swipe.end();
		expect(commit).not.toHaveBeenCalled();
		expect(swipe.consumeClick()).toBe(false);
	});

	it('ignores mouse pointers and a disabled row', () => {
		const mouse = gesture();
		mouse.swipe.start(ev(380, 20, { pointerType: 'mouse' }));
		mouse.swipe.move(ev(100, 20, { pointerType: 'mouse' }));
		expect(mouse.swipe.x).toBe(0);

		const off = gesture(() => false);
		off.swipe.start(ev(380, 20));
		off.swipe.move(ev(100, 20));
		off.swipe.end();
		expect(off.swipe.x).toBe(0);
		expect(off.commit).not.toHaveBeenCalled();
	});
});
