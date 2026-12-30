import { describe, expect, it, vi } from 'vitest';
import { listDevices, micBindsSpeaker, micConstraints, routeToSpeaker } from './devices';

const device = (kind: MediaDeviceKind, deviceId: string, label = '') =>
	({ kind, deviceId, label, groupId: '' }) as MediaDeviceInfo;

describe('audio devices', () => {
	it('asks for the picked mic without failing when it is gone', () => {
		expect(micConstraints()).not.toHaveProperty('deviceId');
		expect(micConstraints('bt')).toMatchObject({ deviceId: { ideal: 'bt' }, echoCancellation: true });
	});

	it('turns only noise suppression off for whispers', () => {
		const normal = micConstraints('bt');
		expect(normal).toMatchObject({ noiseSuppression: true });
		expect(micConstraints('bt', true)).toEqual({ ...normal, noiseSuppression: false });
	});

	it('leaves only echo cancellation out for headphones on a phone', () => {
		expect(micConstraints('usb', false, false)).toEqual({ ...micConstraints('usb'), echoCancellation: false });
	});

	it('knows the phones that play on the microphone\'s device', () => {
		vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Linux; Android 17; wv) Chrome/146' });
		expect(micBindsSpeaker()).toBe(true);
		vi.stubGlobal('navigator', { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X) Chrome/146' });
		expect(micBindsSpeaker()).toBe(false);
		vi.unstubAllGlobals();
	});

	it('lists one kind, skips the default alias and numbers unnamed devices', async () => {
		const media = {
			enumerateDevices: async () => [
				device('audioinput', 'default', 'Default'),
				device('audioinput', 'a', 'Laptop mic'),
				device('audioinput', 'b'),
				device('audiooutput', 'c', 'Headphones')
			]
		};
		expect(await listDevices('audioinput', media)).toEqual([
			{ id: 'a', label: 'Laptop mic' },
			{ id: 'b', label: '🎙 2' }
		]);
		expect(await listDevices('audiooutput', media)).toEqual([{ id: 'c', label: 'Headphones' }]);
		expect(await listDevices('audioinput', undefined)).toEqual([]);
	});

	it('keeps two devices of one name that have ids of their own', async () => {
		const media = {
			enumerateDevices: async () => [device('audiooutput', 'a', 'Screen'), device('audiooutput', 'b', 'Screen')]
		};
		expect((await listDevices('audiooutput', media)).map((d) => d.id)).toEqual(['a', 'b']);
	});

	it('lists devices that share an id once', async () => {
		const media = {
			enumerateDevices: async () => [device('audioinput', 'a', 'Webcam'), device('audioinput', 'a', 'Webcam')]
		};
		expect(await listDevices('audioinput', media)).toEqual([{ id: 'a', label: 'Webcam' }]);
	});

	it('routes playback only when a speaker is picked and the browser can', () => {
		const setSinkId = vi.fn(async () => {});
		routeToSpeaker({ setSinkId });
		expect(setSinkId).not.toHaveBeenCalled();
		routeToSpeaker({ setSinkId }, 'bt');
		expect(setSinkId).toHaveBeenCalledWith('bt');
		expect(() => routeToSpeaker({}, 'bt')).not.toThrow();
	});
});
