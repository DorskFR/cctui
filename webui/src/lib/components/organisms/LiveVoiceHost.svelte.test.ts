// @vitest-environment happy-dom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { notify } from '#lib/notify.svelte.ts';
import { liveSession } from '#lib/voice/liveSession.svelte.ts';
import LiveVoiceHost from './LiveVoiceHost.svelte';

const { config, signOut } = vi.hoisted(() => ({
	config: { data: undefined as { stt: boolean; tts: boolean } | undefined, bump: () => {} },
	signOut: { run: () => {} }
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('#lib/auth.svelte.ts', () => ({
	auth: {
		onSignOut: (fn: () => void) => {
			signOut.run = fn;
			return () => {};
		}
	}
}));
vi.mock('#lib/queries/index.ts', async () => {
	const { createSubscriber } = await import('svelte/reactivity');
	const read = createSubscriber((update) => {
		config.bump = update;
	});
	return {
		useVoiceConfig: () => ({
			get data() {
				read();
				return config.data;
			}
		})
	};
});

let comp: ReturnType<typeof mount>;
const bubble = () => document.querySelector('[data-journey="voice-bubble"]');
const answer = (data: typeof config.data) => {
	config.data = data;
	config.bump();
	flushSync();
};

beforeEach(() => {
	config.data = undefined;
	comp = mount(LiveVoiceHost, { target: document.body, props: { signedIn: true } });
	flushSync();
	liveSession.sessionId = 'a';
	liveSession.sessionName = 'Alpha';
	liveSession.voice.status = 'listening';
	flushSync();
});
afterEach(() => {
	liveSession.end();
	unmount(comp);
	document.body.innerHTML = '';
});

describe('LiveVoiceHost', () => {
	it('shows the bubble only while the session is not on screen, and closing it leaves voice on', () => {
		expect(bubble()?.textContent).toContain('Alpha');
		const close = notify.holdOpen('a');
		flushSync();
		expect(bubble()).toBeNull();
		close();
		flushSync();
		expect(bubble()).not.toBeNull();
		expect(liveSession.active).toBe(true);
	});

	it('ends voice when the server says it has none, not while it has no answer', () => {
		answer({ stt: true, tts: true });
		answer(undefined);
		expect(liveSession.active).toBe(true);
		answer({ stt: true, tts: false });
		expect(liveSession.active).toBe(false);
		expect(bubble()).toBeNull();
	});

	it('puts the mute in the header of the sheet on top, and takes it away with voice or the sheet', async () => {
		const sheet = (kind: string, head: string) => {
			const d = document.createElement('dialog');
			d.dataset.tsu = kind;
			d.innerHTML = `<div class="${head}"><span>Title</span><button>Close</button></div>`;
			d.setAttribute('open', '');
			document.body.append(d);
			return d;
		};
		const mute = (d: Element) => d.querySelector('[data-journey="voice-modal-mute"]');
		const settled = async () => {
			await new Promise((r) => setTimeout(r));
			flushSync();
		};
		const below = sheet('Drawer', 'nc-head');
		await settled();
		expect(mute(below)?.nextElementSibling?.textContent).toBe('Close');
		const top = sheet('Modal', 'sheet-head');
		await settled();
		expect([!!mute(below), !!mute(top)]).toEqual([false, true]);
		top.removeAttribute('open');
		await settled();
		expect([!!mute(below), !!mute(top)]).toEqual([true, false]);
		liveSession.end();
		await settled();
		expect(document.querySelector('[data-journey="voice-modal-mute"]')).toBeNull();
	});

	it('ends voice on sign-out', () => {
		signOut.run();
		expect(liveSession.active).toBe(false);
	});
});
