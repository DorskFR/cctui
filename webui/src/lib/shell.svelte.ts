import { browser, version } from '$app/env';
import { updated } from '$app/state';

/** A device that does not finish a download in this time gets the new version
 *  over the network, as without a service worker. */
export const GIVE_UP_MS = 5 * 60_000;

const worker = () => (browser ? navigator.serviceWorker?.controller : null);

/** Whether a newer version waits, with its files already on the device: a page
 *  load before that would leave a slow network with nothing to show. */
class Shell {
	#ready = $state<string | null>(null);
	#gaveUp = $state(false);

	readonly fresh = $derived(
		updated.current && (this.#gaveUp || !worker() || (this.#ready !== null && this.#ready !== version))
	);

	/** Call during component init. */
	watch() {
		$effect(() => {
			const sw = navigator.serviceWorker;
			if (!sw) return;
			const heard = (e: MessageEvent) => {
				if (e.data?.type === 'shell-ready') this.#ready = e.data.version;
			};
			sw.addEventListener('message', heard);
			worker()?.postMessage({ type: 'shell-hello', version });
			return () => sw.removeEventListener('message', heard);
		});
		$effect(() => {
			if (!updated.current) return;
			worker()?.postMessage({ type: 'shell-sync' });
			const saving = (navigator as { connection?: { saveData?: boolean } }).connection?.saveData;
			const timer = setTimeout(() => (this.#gaveUp = true), saving ? 0 : GIVE_UP_MS);
			return () => clearTimeout(timer);
		});
	}
}

export const shell = new Shell();
