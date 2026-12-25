/** What the page plays aloud besides live voice's own replies (voice notes,
 *  a message read aloud), so an open microphone does not take it for the user. */
const playing = new Set<object>();

export function playsAloud(source: object, on: boolean) {
	if (on) playing.add(source);
	else playing.delete(source);
}

export const isPlayingAloud = (): boolean => playing.size > 0;

const dictating = new Set<object>();

/** The microphone is dictating into a message box: what it hears is for that. */
export function dictates(source: object, on: boolean) {
	if (on) dictating.add(source);
	else dictating.delete(source);
}

export const isDictating = (): boolean => dictating.size > 0;
