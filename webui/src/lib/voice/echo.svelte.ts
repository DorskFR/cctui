import { settings } from '#lib/settings.svelte.ts';
import { listDevices, micBindsSpeaker, micConstraints } from './devices.ts';

export type EchoChoice = 'auto' | 'on' | 'off';
export const ECHO_CHOICES: readonly EchoChoice[] = ['auto', 'on', 'off'];
export const ECHO_KEY = 'cctui:echo';
/** A headset announces itself several times while it connects. */
export const DEVICE_SETTLE_MS = 1000;

export type Headphones = 'wired' | 'usb';

/** What Chromium on Android calls its microphones, in the order it picks one. */
const ANDROID_MICS: readonly [RegExp, Headphones | null][] = [
	[/wired/i, 'wired'],
	[/usb/i, 'usb'],
	[/bluetooth/i, null]
];

/** Headphones on a cable, whose sound the microphone cannot hear. A Bluetooth
 *  headset stays in its call mode either way, and sounds worse without. */
export function cabled(labels: readonly string[]): Headphones | null {
	return ANDROID_MICS.find(([name]) => labels.some((l) => name.test(l)))?.[1] ?? null;
}

function stored(): EchoChoice {
	try {
		const raw = localStorage.getItem(ECHO_KEY);
		return ECHO_CHOICES.find((c) => c === raw) ?? 'auto';
	} catch {
		return 'auto';
	}
}

/** Whether this device's microphone takes out what its speaker plays. Kept on
 *  the device: it hangs on the phone and on what is plugged in. */
export class Echo {
	choice = $state<EchoChoice>(stored());
	headphones = $state<Headphones | null>(null);
	/** The microphone did not open without it. */
	refused = $state(false);
	/** Replies go to the phone's media output, which cancelling would prevent. */
	readonly media = $derived.by(() => settings.voice.phoneHeadphones && micBindsSpeaker());
	readonly on = $derived.by(() =>
		this.choice === 'auto' ? !this.media && !this.headphones : this.choice === 'on'
	);

	pick(choice: EchoChoice) {
		this.choice = choice;
		this.refused = false;
		try {
			localStorage.setItem(ECHO_KEY, choice);
		} catch {
			/* private browsing: it holds until the page closes */
		}
	}

	/** Names are known only once the page may use the microphone. */
	async look() {
		if (!micBindsSpeaker()) return;
		const mics = await listDevices('audioinput');
		const picked = mics.find((d) => d.id === settings.voice.micId);
		this.headphones = cabled((picked ? [picked] : mics).map((d) => d.label));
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
		if (this.on || this.refused) return ask(true);
		try {
			return await ask(false);
		} catch (e) {
			if (e instanceof DOMException && e.name === 'NotAllowedError') throw e;
			const stream = await ask(true);
			this.refused = true;
			return stream;
		}
	}
}

export const echo = new Echo();
