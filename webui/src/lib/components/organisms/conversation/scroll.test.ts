// @vitest-environment happy-dom
import { describe, expect, it, vi } from 'vitest';
import { ScrollController } from './scroll.svelte';

// Mutations must go through `c.scroller`: the field is `$state`, and its proxy
// caches values read off the raw object.
type ScrollerStub = { scrollHeight: number; clientHeight: number; scrollTop: number };

function attach(c: ScrollController, init: ScrollerStub): ScrollerStub {
	c.scroller = { ...init } as unknown as HTMLElement;
	return c.scroller as unknown as ScrollerStub;
}

describe('ScrollController layout-induced scrolls', () => {
	it('re-pins when the viewport shrinks (brief strip expands) while stuck', () => {
		const c = new ScrollController();
		const el = attach(c, { scrollHeight: 2000, clientHeight: 800, scrollTop: 1200 });
		c.resetForSession();
		c.onScroll();
		expect(c.stuck).toBe(true);

		// The strip takes 200px of viewport height; the browser fires a scroll
		// event with the old scrollTop.
		el.clientHeight = 600;
		c.onScroll();
		expect(c.stuck).toBe(true);
		expect(el.scrollTop).toBe(el.scrollHeight);
	});

	it('a shrink cannot unstick even when the resulting position is far from the bottom', () => {
		const c = new ScrollController();
		const el = attach(c, { scrollHeight: 5000, clientHeight: 800, scrollTop: 4200 });
		c.resetForSession();
		c.onScroll();
		el.clientHeight = 400;
		el.scrollTop = 100;
		c.onScroll();
		expect(c.stuck).toBe(true);
	});

	it('collapsing the strip again (viewport grows back) keeps the bottom pin', () => {
		const c = new ScrollController();
		const el = attach(c, { scrollHeight: 2000, clientHeight: 600, scrollTop: 1400 });
		c.resetForSession();
		c.onScroll();
		el.clientHeight = 800;
		el.scrollTop = 1200;
		c.onScroll();
		expect(c.stuck).toBe(true);
	});

	it('a genuine user scroll-up still unsticks', () => {
		const c = new ScrollController();
		const el = attach(c, { scrollHeight: 2000, clientHeight: 800, scrollTop: 1200 });
		c.resetForSession();
		c.onScroll();
		c.markUserScroll();
		el.scrollTop = 100;
		c.onScroll();
		expect(c.stuck).toBe(false);
	});

	it('unstick() drops the bottom pin', () => {
		const c = new ScrollController();
		attach(c, { scrollHeight: 2000, clientHeight: 800, scrollTop: 1200 });
		c.unstick();
		expect(c.stuck).toBe(false);
	});
});

describe('ScrollController.centerOnSeq', () => {
	it('returns false when the seq is not mounted', () => {
		const c = new ScrollController();
		c.scroller = { querySelector: () => null } as unknown as HTMLElement;
		expect(c.centerOnSeq(42)).toBe(false);
	});

	it('centres the line, unsticks, and flashes it', () => {
		const classes = new Set<string>();
		const node = {
			offsetTop: 1000,
			clientHeight: 100,
			classList: {
				add: (c: string) => classes.add(c),
				remove: (c: string) => classes.delete(c)
			},
			offsetWidth: 0
		};
		const raw = {
			offsetTop: 0,
			clientHeight: 500,
			scrollTop: 0,
			scrollHeight: 4000,
			querySelector: (sel: string) => (sel === '[data-seq="42"]' ? node : null)
		} as unknown as HTMLElement;
		const c = new ScrollController();
		c.scroller = raw;
		const el = c.scroller as HTMLElement;
		expect(c.centerOnSeq(42)).toBe(true);
		expect(c.stuck).toBe(false);
		// 1000 - (500 - 100) / 2
		expect(el.scrollTop).toBe(800);
		expect(classes.has('line-focus')).toBe(true);
	});
});

describe('ScrollController while the reader is scrolled up', () => {
	function scrolledUp() {
		const c = new ScrollController();
		const el = attach(c, { scrollHeight: 2000, clientHeight: 800, scrollTop: 400 });
		c.unstick();
		return { c, el };
	}

	it('an appended message neither moves scrollTop nor re-sticks', () => {
		const { c, el } = scrolledUp();
		el.scrollHeight = 2600;
		c.followIfStuck();
		c.onScroll();
		expect(el.scrollTop).toBe(400);
		expect(c.stuck).toBe(false);
	});

	it('content shrinking under the reader onto the bottom does not re-stick', () => {
		const { c, el } = scrolledUp();
		// A bubble above re-clamps; the browser clamps scrollTop to the new max.
		el.scrollHeight = 1200;
		c.onScroll();
		expect(el.scrollTop).toBe(400);
		expect(c.stuck).toBe(false);
	});

	it('a scrollbar drag down to the bottom still re-pins', () => {
		const { c, el } = scrolledUp();
		el.scrollTop = 1200;
		c.onScroll();
		expect(c.stuck).toBe(true);
	});

	it('the user’s own send re-pins', () => {
		const { c } = scrolledUp();
		c.stickToBottom();
		expect(c.stuck).toBe(true);
	});
});

describe('ScrollController at the bottom', () => {
	it('follows an appended message', async () => {
		const c = new ScrollController();
		const el = attach(c, { scrollHeight: 2000, clientHeight: 800, scrollTop: 1200 });
		c.resetForSession();
		el.scrollHeight = 2600;
		c.followIfStuck();
		await new Promise((r) => requestAnimationFrame(r));
		expect(el.scrollTop).toBe(2600);
		expect(c.stuck).toBe(true);
	});
});

describe('ScrollController.expansions', () => {
	it('keeps bubbles open by seq and reports reading from the pin', () => {
		const c = new ScrollController();
		attach(c, { scrollHeight: 2000, clientHeight: 800, scrollTop: 400 });
		expect(c.expansions.reading()).toBe(false);
		c.unstick();
		expect(c.expansions.reading()).toBe(true);
		c.expansions.set(7, true);
		expect(c.expansions.isOpen(7)).toBe(true);
		c.expansions.set(7, false);
		expect(c.expansions.isOpen(7)).toBe(false);
	});

	it('forgets open bubbles on a session switch', () => {
		const c = new ScrollController();
		c.expansions.set(7, true);
		c.resetForSession();
		expect(c.expansions.isOpen(7)).toBe(false);
	});
});

describe('ScrollController while a text grows with every paint', () => {
	it('lets a slow finger get away from the bottom, and follows again once it rests there', () => {
		const clock = vi.spyOn(performance, 'now').mockReturnValue(10_000);
		const c = new ScrollController();
		const el = attach(c, { scrollHeight: 2000, clientHeight: 600, scrollTop: 1400 });
		c.onScroll();
		const paint = () => {
			el.scrollHeight += 1;
			c.followGrowth();
		};
		for (let n = 0; n < 8; n++) {
			clock.mockReturnValue(10_000 + n * 50);
			c.markScrollGesture();
			el.scrollTop -= 10;
			c.onScroll();
			paint();
		}
		expect(c.stuck).toBe(false);
		expect(el.scrollTop).toBe(1320);

		c.jumpToBottom();
		c.markScrollGesture();
		el.scrollTop -= 10;
		c.onScroll();
		clock.mockReturnValue(20_000);
		paint();
		expect(c.stuck).toBe(true);
		expect(el.scrollTop).toBe(el.scrollHeight);
		clock.mockRestore();
	});
});
