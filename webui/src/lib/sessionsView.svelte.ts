import { browser } from '$app/env';
import { drafts, LIST_VIEW } from './drafts';

export type ViewMode = 'list' | 'grid';

export const VIEW_MODES: ViewMode[] = ['list', 'grid'];

/** `card` is the stored name for `grid`; anything unknown opens the list. */
export function parseViewMode(raw: string | null | undefined): ViewMode {
	return raw === 'card' || raw === 'grid' ? 'grid' : 'list';
}
export const serializeViewMode = (v: ViewMode): string => v === 'grid' ? 'card' : v;

class SessionsView {
	#mode = $state<ViewMode>('list');

	constructor() {
		if (browser) this.#mode = parseViewMode(drafts.get(LIST_VIEW));
	}

	// Sole owner of the value AND of persisting it: a second owner that re-seeds
	// on mount fights whoever just changed the mode.
	get mode(): ViewMode {
		return this.#mode;
	}
	set mode(v: ViewMode) {
		this.#mode = v;
		drafts.set(LIST_VIEW, serializeViewMode(v));
	}
}

export const sessionsView = new SessionsView();
