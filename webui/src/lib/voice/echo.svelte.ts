import { settings } from '#lib/settings.svelte.ts';
import { listDevices, micBindsSpeaker, micConstraints } from './devices.ts';

export const ECHO_KEY = 'cctui:echo';
/** A headset announces itself several times while it connects. */
export const DEVICE_SETTLE_MS = 1000;

/** What Chromium on Android calls headphones on a cable, whose sound the
 *  microphone cannot hear. A Bluetooth headset stays in its call mode either
 *  way, and sounds worse without. */
const CABLED = /wired|usb/i;

function stored(): boolean {
	try {
		return localStorage.getItem(ECHO_KEY) !== 'off';
	} catch {
		return true;
	}
}

/** Whether this device's microphone takes out what its speaker plays. Kept on
 *  the device: it hangs on the phone and on what is plugged in. */
export class Echo {
	/** Cancel wherever the microphone can hear the replies; else never. */
	wanted = $state(stored());
	#cabled = $state(false);
	/** The microphone did not open without it. */
	#refused = false;
	/** Off too while replies go to the phone's media output, which cancelling
	 *  would prevent. */
	readonly on = $derived.by(
		() => this.wanted && !this.#cabled && !(settings.voice.phoneHeadphones && micBindsSpeaker())
	);

	want(on: boolean) {
		this.wanted = on;
		this.#refused = false;
		try {
			localStorage.setItem(ECHO_KEY, on ? 'on' : 'off');
		} catch {
			/* private browsing: it holds until the page closes */
		}
	}

	/** Names are known only once the page may use the microphone. */
	async look() {
		if (!micBindsSpeaker()) return;
		const mics = await listDevices('audioinput');
		const picked = mics.find((d) => d.id === settings.voice.micId);
		this.#cabled = (picked ? [picked] : mics).some((d) => CABLED.test(d.label));
	}

	/** Follows what is plugged in; returns what ends it. */
	watch(): () => void {
		const media = navigator.mediaDevices;
		let timer: ReturnType<typeof setTimeout> | undefined;
		const changed = () => {
			clearTimeout(timer);
			timer = setTimeout(() => void this.look(), DEVICE_SETTLE_MS);
		};
		void this.look();
		media?.addEventListener?.('devicechange', changed);
		return () => {
			clearTimeout(timer);
			media?.removeEventListener?.('devicechange', changed);
		};
	}

	/** Opens the microphone, with cancelling after all where it fails without. */
	async open(micId?: string, whisper = false): Promise<MediaStream> {
		const ask = (cancel: boolean) =>
			navigator.mediaDevices.getUserMedia({ audio: micConstraints(micId, whisper, cancel) });
		if (this.on || this.#refused) return ask(true);
		try {
			return await ask(false);
		} catch (e) {
			if (e instanceof DOMException && e.name === 'NotAllowedError') throw e;
			const stream = await ask(true);
			this.#refused = true;
			return stream;
		}
	}
}

export const echo = new Echo();
