import { describe, expect, it } from 'vitest';
import { apart, binAt, caught, dropped, LARGE_PX, position, SMALL_PX, type Spot } from './bubblePlace';

const field = { width: 390, height: 600 };
const spot = (side: 'left' | 'right', y: number, size = SMALL_PX): Spot => ({ place: { side, y }, size });

describe('voice bubbles on the page', () => {
	it('stay in the field on their edge', () => {
		expect(position(spot('left', 0), field)).toEqual({ x: 10, y: 0 });
		expect(position(spot('right', 1, LARGE_PX), field)).toEqual({ x: 390 - 68 - 10, y: 600 - 68 });
		expect(position(spot('right', 3), field).y).toBe(600 - SMALL_PX);
	});
	it('go to the nearest edge when let go, also below or above the field', () => {
		expect(dropped(100, 300, SMALL_PX, field).side).toBe('left');
		expect(dropped(220, 900, SMALL_PX, field)).toEqual({ side: 'right', y: 1 });
		expect(dropped(10, -50, SMALL_PX, field)).toEqual({ side: 'left', y: 0 });
	});
	it('stick to the target low in the middle, and only near it', () => {
		const { x, y } = binAt(field);
		expect(x).toBe(195);
		expect(y).toBeLessThan(600);
		const at = (dx: number) => caught(x + dx - SMALL_PX / 2, y - SMALL_PX / 2, SMALL_PX, field);
		expect([at(0), at(70), at(-70), at(90), at(-150)]).toEqual([true, true, true, false, false]);
	});
	it('never lie over each other, and the one just put stays', () => {
		for (const y of [0, 0.3, 0.5, 1]) {
			const spots = { a: spot('right', y, LARGE_PX), b: spot('right', y), c: spot('right', y + 0.02), d: spot('left', y) };
			const placed = apart(spots, 'a', field);
			const box = (id: keyof typeof spots) => {
				const top = position({ place: placed[id], size: spots[id].size }, field).y;
				return [top, top + spots[id].size];
			};
			const row = [box('a'), box('b'), box('c')].sort((p, q) => p[0] - q[0]);
			expect(row[1][0]).toBeGreaterThanOrEqual(row[0][1]);
			expect(row[2][0]).toBeGreaterThanOrEqual(row[1][1]);
			expect(row[2][1]).toBeLessThanOrEqual(field.height + 0.01);
			expect(placed.d).toEqual({ side: 'left', y });
			if (y === 0.3 || y === 0.5) expect(placed.a.y).toBeCloseTo(y, 1);
		}
	});
	it('go across when an edge is too short for all, as on a phone on its side', () => {
		const low = { width: 844, height: 250 };
		const spots = Object.fromEntries(
			['a', 'b', 'c', 'd', 'e'].map((id, i) => [id, spot('right', i / 4, i ? SMALL_PX : LARGE_PX)])
		);
		const placed = apart(spots, 'a', low);
		expect(placed.a.side).toBe('right');
		for (const side of ['left', 'right']) {
			const row = Object.keys(spots)
				.filter((id) => placed[id].side === side)
				.map((id) => [position({ place: placed[id], size: spots[id].size }, low).y, spots[id].size])
				.sort((p, q) => p[0] - q[0]);
			for (let i = 1; i < row.length; i++) expect(row[i][0]).toBeGreaterThanOrEqual(row[i - 1][0] + row[i - 1][1]);
		}
	});
});
