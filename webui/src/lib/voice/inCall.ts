/** For what loads the page anew by itself, and would end a call. Kept apart from live
 *  voice: the code that asks runs on every page. */
let running = false;

export const inCall = (): boolean => running;

export function callRuns(on: boolean) {
	running = on;
}
