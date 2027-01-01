import { createSubscriber } from 'svelte/reactivity';

/** What the page plays aloud besides live voice's own replies (voice notes,
 *  a message read aloud), so an open microphone does not take it for the user. */
const playing = new Map<object, () => void>();
let changed = () => {};
const follow = createSubscriber((update) => {
	changed = update;
	return () => (changed = () => {});
});

/** `stop` silences it. */
export function playsAloud(source: object, on: boolean, stop = () => {}) {
	if (on) playing.set(source, stop);
	else if (playing.delete(source)) lastAloud = Date.now();
	changed();
}

let lastAloud = 0;
/** When something of it sounded last. */
export const aloudUntil = (): number => (playing.size ? Date.now() : lastAloud);

export const isPlayingAloud = (): boolean => playing.size > 0;

/** The same, for what is drawn from it. */
export function soundsAloud(): boolean {
	follow();
	return isPlayingAloud();
}

export function stopAloud() {
	for (const stop of [...playing.values()]) stop();
}

const dictating = new Set<object>();

/** The microphone is dictating into a message box: what it hears is for that. */
export function dictates(source: object, on: boolean) {
	if (on) dictating.add(source);
	else dictating.delete(source);
}

export const isDictating = (): boolean => dictating.size > 0;
