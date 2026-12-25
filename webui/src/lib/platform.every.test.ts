import { afterAll, afterEach, expect, it, vi } from 'vitest';
import { isArchiveChord, isFindChord, isMac, isSubmitChord, submitChord } from './platform';

let cases = 0;
let wrong: string[] = [];
const same = (input: unknown, got: unknown, want: unknown) => {
	cases++;
	const [g, w] = [JSON.stringify(got), JSON.stringify(want)];
	if (g !== w && wrong.length < 10) wrong.push(`${JSON.stringify(input)}: ${g}, not ${w}`);
};
const settle = () => {
	const found = wrong;
	wrong = [];
	expect(found).toEqual([]);
};
afterAll(() => console.info(`akashi: {"cases": ${cases}, "complete": true}`));
afterEach(() => vi.unstubAllGlobals());

const MAC = 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)';
/** What a browser says of itself, and whether its shortcuts use the command key. */
const BROWSERS: [{ platform?: string; userAgent?: string } | undefined, boolean][] = [
	[{ platform: 'MacIntel', userAgent: MAC }, true], [{ platform: '', userAgent: MAC }, true], [{ platform: 'MacIntel' }, true],
	[{ platform: 'iPhone', userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X)' }, true], [{ platform: 'iPad', userAgent: '' }, true],
	[{ platform: 'Win32', userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)' }, false], [{ platform: 'Linux x86_64', userAgent: 'Mozilla/5.0 (X11; Linux x86_64)' }, false],
	[{ platform: 'Linux armv81', userAgent: 'Mozilla/5.0 (Linux; Android 16)' }, false], [{}, false], [undefined, false]
];

const presses = ['Enter', 'e', 'E', 'f', 'F', 'x', 'é', 'Escape', ''].flatMap((key) =>
	Array.from({ length: 16 }, (_, held) => ({ key, ctrlKey: !!(held & 1), metaKey: !!(held & 2), altKey: !!(held & 4), shiftKey: !!(held & 8) }))
);

// Archive and find take the platform's own modifier and no other key with it, so the other platform's
// shortcuts stay free; submit takes either. Nine keys with every set of modifiers on ten browsers.
it('knows the shortcuts of a platform', () => {
	for (const [browser, mac] of BROWSERS) {
		vi.stubGlobal('navigator', browser);
		same(browser, isMac(), mac);
		for (const press of presses) {
			const e = press as KeyboardEvent;
			const own = !press.altKey && !press.shiftKey && press.metaKey === mac && press.ctrlKey === !mac;
			same([browser, press], [isArchiveChord(e), isFindChord(e), isSubmitChord(e)], [own && 'eE'.includes(press.key || '-'), own && 'fF'.includes(press.key || '-'), press.key === 'Enter' && (press.ctrlKey || press.metaKey)]);
		}
	}
	settle();
});

// A submit chord runs the newest action once and is used up only when that did something; after the end
// nothing runs. Every press, with an action that does and one that doesn't.
it('submits once', () => {
	for (const acts of [true, false]) for (const press of presses) {
		const node = new EventTarget();
		let [old, runs] = [0, 0];
		const send = () => {
			const e = Object.assign(new Event('keydown', { cancelable: true }), press);
			node.dispatchEvent(e);
			return e.defaultPrevented;
		};
		const action = submitChord(node as unknown as HTMLElement, () => ++old > 0);
		action.update(() => ++runs > 0 && acts);
		const chord = press.key === 'Enter' && (press.ctrlKey || press.metaKey);
		same([acts, press], [send(), runs, old], [chord && acts, chord ? 1 : 0, 0]);
		action.destroy();
		same([acts, press, 'ended'], [send(), runs, old], [false, chord ? 1 : 0, 0]);
	}
	settle();
});
