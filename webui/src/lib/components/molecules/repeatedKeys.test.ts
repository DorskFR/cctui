// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('#lib/voice/devices.ts', async (original) => ({
	...(await original<object>()),
	listDevices: async () => {
		const { listDevices } = await original<typeof import('#lib/voice/devices.ts')>();
		const d = { kind: 'audiooutput', deviceId: 'same', label: 'Screen' } as MediaDeviceInfo;
		return listDevices('audiooutput', { enumerateDevices: async () => [d, d] });
	}
}));
import DeviceSelect from './DeviceSelect.svelte';
import ModelPicker from './ModelPicker.svelte';

let app: ReturnType<typeof mount> | undefined;
afterEach(async () => {
	if (app) await unmount(app);
	document.body.innerHTML = '';
});

const options = () => [...document.querySelectorAll('option')].map((o) => o.textContent?.trim());

describe('lists from outside that name the same thing twice', () => {
	it('shows two speakers of one id as one', async () => {
		app = mount(DeviceSelect, { target: document.body, props: { kind: 'speaker' } });
		await vi.waitFor(() => expect(options().filter((o) => o === 'Screen')).toHaveLength(1));
	});

	it('shows a model catalog that repeats a model', () => {
		const twice = { v: 'm1', label: 'Model one', disabled: false };
		app = mount(ModelPicker, { target: document.body, props: { id: 'x', value: 'm1', options: [twice, twice] } as never });
		flushSync();
		expect(options().filter((o) => o?.includes('Model one')).length).toBeGreaterThan(0);
	});
});
