/** Where the round voice bubbles sit: on the left or right edge of a field that
 *  leaves out the header, the composer and the navigation. */

export interface Place {
	side: 'left' | 'right';
	/** From the top (0) to the bottom (1) of the field. */
	y: number;
}
export interface Field {
	width: number;
	height: number;
}
export interface Spot {
	place: Place;
	size: number;
}

/** What a finger hits; the glass in it may be smaller. */
export const SMALL_PX = 46;
export const LARGE_PX = 56;
const EDGE_PX = 6;
const BETWEEN_PX = 6;

const clamp = (v: number, max: number) => Math.max(0, Math.min(max, v));

export function position({ place, size }: Spot, field: Field): { x: number; y: number } {
	// Large and small ones have their centres on one line.
	const edge = EDGE_PX + (LARGE_PX - size) / 2;
	return {
		x: place.side === 'left' ? edge : Math.max(edge, field.width - size - edge),
		y: clamp(place.y, 1) * Math.max(0, field.height - size)
	};
}

/** Let go at `x`, `y`: to the nearest edge. */
export function dropped(x: number, y: number, size: number, field: Field): Place {
	const room = Math.max(1, field.height - size);
	return { side: x + size / 2 < field.width / 2 ? 'left' : 'right', y: clamp(y / room, 1) };
}

export const BIN_PX = 64;
/** A bubble whose centre is this close to the target sticks to it. */
const CATCH_PX = 80;

/** The centre of the target that ends a bubble: low in the middle of the field. */
export const binAt = (field: Field) => ({ x: field.width / 2, y: field.height - BIN_PX / 2 - EDGE_PX });

/** Whether a bubble held at `x`, `y` sticks to the target. */
export function caught(x: number, y: number, size: number, field: Field): boolean {
	const bin = binAt(field);
	return Math.hypot(x + size / 2 - bin.x, y + size / 2 - bin.y) < CATCH_PX;
}

/** Moves the others on an edge just enough that none lies over another;
 *  `first` stays where it was put, as far as there is room. */
export function apart(spots: Record<string, Spot>, first: string, field: Field): Record<string, Place> {
	const out = Object.fromEntries(Object.entries(spots).map(([id, s]) => [id, { ...s.place }]));
	const need = (side: Place['side']) =>
		Object.keys(spots)
			.filter((id) => out[id].side === side)
			.reduce((sum, id) => sum + spots[id].size + BETWEEN_PX, -BETWEEN_PX);
	// More than an edge holds, as on a phone on its side: some go across.
	for (const side of ['right', 'left'] as const) {
		const other = side === 'left' ? 'right' : 'left';
		const movable = Object.keys(spots).filter((id) => out[id].side === side && id !== first);
		while (movable.length && need(side) > field.height && need(other) + SMALL_PX + BETWEEN_PX <= field.height) {
			out[movable.pop() as string].side = other;
		}
	}
	for (const side of ['left', 'right'] as const) {
		const on = Object.keys(spots).filter((id) => out[id].side === side);
		const top = (id: string) => position({ place: out[id], size: spots[id].size }, field).y;
		const put = (id: string, y: number) => {
			const room = Math.max(1, field.height - spots[id].size);
			out[id].y = clamp(y / room, 1);
		};
		on.sort((a, b) => top(a) - top(b) || Number(b === first) - Number(a === first));
		const from = Math.max(0, on.indexOf(first));
		for (let i = from + 1; i < on.length; i++) {
			put(on[i], Math.max(top(on[i]), top(on[i - 1]) + spots[on[i - 1]].size + BETWEEN_PX));
		}
		for (let i = from - 1; i >= 0; i--) {
			put(on[i], Math.min(top(on[i]), top(on[i + 1]) - spots[on[i]].size - BETWEEN_PX));
		}
		// Pushed against an end: the row moves back as one.
		for (let i = on.length - 2; i >= 0; i--) {
			put(on[i], Math.min(top(on[i]), top(on[i + 1]) - spots[on[i]].size - BETWEEN_PX));
		}
		for (let i = 1; i < on.length; i++) {
			put(on[i], Math.max(top(on[i]), top(on[i - 1]) + spots[on[i - 1]].size + BETWEEN_PX));
		}
	}
	return out;
}

/** A place no bubble has yet: down the right edge. */
export function freshPlace(taken: number): Place {
	return { side: 'right', y: Math.min(0.9, 0.15 + taken * 0.17) };
}
