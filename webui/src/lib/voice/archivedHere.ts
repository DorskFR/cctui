/** Sessions a person archived on this page. Unlike one the server archived, none
 *  of them is followed by another: voice need not wait for that. */
type Told = (ids: readonly string[]) => void;
const listening = new Set<Told>();

export function onArchivedHere(fn: Told): () => void {
	listening.add(fn);
	return () => listening.delete(fn);
}

export function archivedHere(ids: readonly string[]) {
	for (const fn of listening) fn(ids);
}
