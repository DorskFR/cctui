import { toasts } from '@dorsk/tsumikit';
import { m } from '#lib/paraglide/messages.js';
import { type Outage, retryCountdown } from '#lib/backendHealth.svelte.ts';

export interface ReconnectView {
	outage: Outage;
	nextRetryAt: number | null;
	probing: boolean;
}

export class ReconnectToast {
	#id: number | null = null;
	#dismissed = false;

	constructor(private retry: () => void) {}

	sync(view: ReconnectView, at: number) {
		if (view.outage !== 'reconnecting') {
			this.clear();
			this.#dismissed = false;
			return;
		}
		if (this.#dismissed) return;
		const seconds = retryCountdown(view.nextRetryAt, view.probing, at);
		const fields = {
			tone: 'warn' as const,
			busy: view.probing,
			detail: seconds === null ? undefined : m.reconnect_next_retry({ seconds })
		};
		if (this.#id !== null) {
			const id = this.#id;
			if (toasts.items.some((t) => t.id === id && !t.leaving)) {
				toasts.update(id, { message: m.reconnect_title(), ...fields });
			} else {
				this.#id = null;
				this.#dismissed = true;
			}
			return;
		}
		this.#id = toasts.status(m.reconnect_title(), {
			...fields,
			action: { label: m.reconnect_retry(), run: () => this.retry() }
		});
	}

	clear() {
		if (this.#id !== null) toasts.dismiss(this.#id);
		this.#id = null;
	}
}
