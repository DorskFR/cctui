// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { settings } from '#lib/settings.svelte.ts';
import { DEVICE_SETTLE_MS, Echo, ECHO_KEY } from './echo.svelte';

const android = vi.hoisted(() => ({ is: true }));
vi.mock('./devices.ts', async (importOriginal) => ({
	...(await importOriginal<typeof import('./devices.ts')>()),
	micBindsSpeaker: () => android.is
}));

let labels: string[] = [];
let plugged = () => {};
const asked: MediaTrackConstraints[] = [];
let answer = async (_: MediaTrackConstraints): Promise<MediaStream> => ({}) as MediaStream;

beforeEach(() => {
	android.is = true;
	labels = [];
	asked.length = 0;
	answer = async () => ({}) as MediaStream;
	localStorage.clear();
	settings.setVoice({ phoneHeadphones: false, micId: '' });
	vi.stubGlobal('navigator', {
		userAgent: 'Android',
		mediaDevices: {
			enumerateDevices: async () => labels.map((label, i) => ({ kind: 'audioinput', deviceId: `d${i}`, label })),
			getUserMedia: ({ audio }: { audio: MediaTrackConstraints }) => {
				asked.push(audio);
				return answer(audio);
			},
			addEventListener: (_: string, fn: () => void) => (plugged = fn),
			removeEventListener: () => {}
		}
	});
});
afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

const PHONE = ['Speakerphone', 'Headset earpiece'];

describe('on', () => {
	it.each([
		['loudspeaker', PHONE, true],
		['wired', [...PHONE, 'Wired headset'], false],
		['USB', [...PHONE, 'USB audio'], false],
		['Bluetooth', [...PHONE, 'Bluetooth headset'], true],
		['a cable before Bluetooth', [...PHONE, 'Bluetooth headset', 'USB audio'], false],
		['names not known yet', ['', ''], true]
	])('%s', async (_, names, want) => {
		labels = names;
		const e = new Echo();
		await e.look();
		expect(e.on).toBe(want);
	});

	it('goes off with a cable on Android and back on without, once it settled', async () => {
		vi.useFakeTimers();
		labels = PHONE;
		const e = new Echo();
		const end = e.watch();
		await vi.advanceTimersByTimeAsync(0);
		expect(e.on).toBe(true);
		labels = [...PHONE, 'Wired headset'];
		plugged();
		await vi.advanceTimersByTimeAsync(DEVICE_SETTLE_MS - 1);
		expect(e.on).toBe(true);
		await vi.advanceTimersByTimeAsync(1);
		expect(e.on).toBe(false);
		end();
	});

	it('lets the microphone the user picked decide', async () => {
		labels = ['Speakerphone', 'Wired headset'];
		settings.setVoice({ micId: 'd0' });
		const e = new Echo();
		await e.look();
		expect(e.on).toBe(true);
	});

	it('stays on elsewhere, whatever the names say', async () => {
		android.is = false;
		labels = ['Wired headset'];
		const e = new Echo();
		await e.look();
		expect(e.on).toBe(true);
	});

	it('is off while replies go to the phone\'s headphones', () => {
		settings.setVoice({ phoneHeadphones: true });
		expect(new Echo().on).toBe(false);
	});
});

describe('the switch', () => {
	it.each([
		[null, true],
		['auto', true],
		['on', true],
		['off', false]
	])('saved as %s', (saved, on) => {
		if (saved) localStorage.setItem(ECHO_KEY, saved);
		expect(new Echo()).toMatchObject({ wanted: on, on });
	});

	it('off is never, kept on this device, and leaves the account settings alone', async () => {
		const before = JSON.stringify(settings.voice);
		const e = new Echo();
		e.want(false);
		await e.open();
		expect(asked).toMatchObject([{ echoCancellation: false }]);
		expect(JSON.stringify(settings.voice)).toBe(before);
		expect(new Echo().on, 'after a reload').toBe(false);
		e.want(true);
		await e.open();
		expect(asked[1]).toMatchObject({ echoCancellation: true });
		expect(new Echo().on).toBe(true);
	});

	it('falls back to cancelling where the microphone does not open without', async () => {
		answer = async (c) => {
			if (!c.echoCancellation) throw new DOMException('', 'NotReadableError');
			return {} as MediaStream;
		};
		const e = new Echo();
		e.want(false);
		await e.open('usb', true);
		await e.open('usb', true);
		expect(asked.map((c) => c.echoCancellation), 'tried once').toEqual([false, true, true]);
	});

	it('does not ask twice when the user said no', async () => {
		answer = async () => {
			throw new DOMException('', 'NotAllowedError');
		};
		const e = new Echo();
		e.want(false);
		await expect(e.open()).rejects.toThrow();
		expect(asked).toHaveLength(1);
	});
});
