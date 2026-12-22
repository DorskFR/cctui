/** What the page plays aloud besides live voice's own replies (voice notes,
 *  a message read aloud), so an open microphone does not take it for the user. */
const playing = new Set<object>();

export function playsAloud(source: object, on: boolean) {
	if (on) playing.add(source);
	else playing.delete(source);
}

export const isPlayingAloud = (): boolean => playing.size > 0;
