import { browser } from "$app/env";

/** Without input for this long, nobody is taken to be reading. */
export const PRESENT_MS = 5 * 60_000;
/** No `scroll`: the page scrolls by itself when a message arrives. */
const INPUT = ['pointerdown', 'pointermove', 'keydown', 'wheel', 'touchstart', 'touchmove'] as const;

/**
 * Whether somebody is at this page: it is visible, and it had input lately.
 * A hidden tab keeps its socket, so what arrives there was not read.
 */
export class Attention {
	/** Moves when somebody comes back, so that what waited for them runs again. */
	returned = $state(0);
	/** `present`, for what has to act once somebody leaves. */
	here = $state(false);
	#inputAt = Date.now();
	#leaves: ReturnType<typeof setTimeout> | undefined;

	constructor() {
		if (!browser) return;
		const input = () => this.#input();
		for (const kind of INPUT) window.addEventListener(kind, input, { capture: true, passive: true });
		window.addEventListener('focus', input);
		document.addEventListener('visibilitychange', input);
		this.#look();
	}

	present(): boolean {
		return browser && document.visibilityState === 'visible' && Date.now() - this.#inputAt < PRESENT_MS;
	}

	/** Looks again when the input would be too old: a move of the pointer sets no timer. */
	#look() {
		clearTimeout(this.#leaves);
		this.here = this.present();
		if (this.here) this.#leaves = setTimeout(() => this.#look(), this.#inputAt + PRESENT_MS - Date.now());
	}

	#away = browser && document.visibilityState !== 'visible';

	#input() {
		if (document.visibilityState !== 'visible') {
			this.#away = true;
			this.#look();
			return;
		}
		const back = this.#away || !this.present();
		this.#away = false;
		this.#inputAt = Date.now();
		if (!back) return;
		this.#look();
		this.returned++;
	}
}

export const attention = new Attention();
