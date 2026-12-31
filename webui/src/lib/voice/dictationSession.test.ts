import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

type Reply = { text: string };
type PostForm = (path: string, form: FormData, opts?: { signal?: AbortSignal }) => Promise<Reply>;

const { postForm, toast } = vi.hoisted(() => ({
	postForm: vi.fn<PostForm>(async () => ({ text: 'hello there' })),
	toast: { error: vi.fn(), info: vi.fn() }
}));
vi.mock('#lib/api.ts', () => ({ api: { postForm }, errMessage: (e: unknown) => String(e) }));
vi.mock('./wakeSpeech', () => ({ wakeSpeech: vi.fn() }));
vi.mock('#lib/toast.svelte.ts', () => ({ toasts: toast }));
vi.mock('#lib/settings.svelte.ts', () => ({
	settings: { voice: { micId: null, language: 'auto', autoSend: false } }
}));

import { DictationSession, TRANSCRIBE_TIMEOUT_MS } from './dictationSession.svelte.ts';

let clip = 'x'.repeat(100);

class FakeRecorder {
	state = 'inactive';
	mimeType = 'audio/webm';
	ondataavailable: ((e: { data: Blob }) => void) | null = null;
	onstop: (() => void) | null = null;
	static isTypeSupported = () => true;
	start() {
		this.state = 'recording';
	}
	stop() {
		this.state = 'inactive';
		if (clip) this.ondataavailable?.({ data: new Blob([clip]) });
		this.onstop?.();
	}
}

const settle = async () => {
	for (let i = 0; i < 10; i++) await Promise.resolve();
};

function abortableStall(): { signal: () => AbortSignal | undefined; reply: (r: Reply) => void } {
	let signal: AbortSignal | undefined;
	let reply: (r: Reply) => void = () => {};
	postForm.mockImplementationOnce(
		(_p, _f, opts) =>
			new Promise<Reply>((resolve, reject) => {
				signal = opts?.signal;
				reply = resolve;
				signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError')));
			})
	);
	return { signal: () => signal, reply: (r) => reply(r) };
}

async function recorded(session: DictationSession) {
	session.toggle();
	await settle();
	expect(session.phase).toBe('recording');
	vi.advanceTimersByTime(3000);
	session.toggle();
	await settle();
}

const ondictated = vi.fn();

beforeEach(() => {
	vi.useFakeTimers();
	vi.stubGlobal('navigator', {
		mediaDevices: { getUserMedia: async () => ({ getTracks: () => [{ stop: vi.fn() }] }) }
	});
	vi.stubGlobal('MediaRecorder', FakeRecorder);
	clip = 'x'.repeat(100);
	postForm.mockClear();
	ondictated.mockClear();
	toast.error.mockClear();
	toast.info.mockClear();
});

afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
});

describe('DictationSession transcribing exit', () => {
	it('hands a transcript over once it is back', async () => {
		const s = new DictationSession(ondictated);
		await recorded(s);
		expect(s.phase).toBe('idle');
		expect(ondictated).toHaveBeenCalledWith('hello there', false);
	});

	it('cancel during transcribing aborts the request and returns to idle at once', async () => {
		const req = abortableStall();
		const s = new DictationSession(ondictated);
		await recorded(s);
		expect(s.phase).toBe('transcribing');
		s.cancel();
		expect(s.phase).toBe('idle');
		expect(req.signal()?.aborted).toBe(true);
		await settle();
		expect(s.phase).toBe('idle');
		expect(ondictated).not.toHaveBeenCalled();
		expect(toast.error).not.toHaveBeenCalled();
	});

	it('hands words that come back after the view is left to whoever keeps them', async () => {
		const req = abortableStall();
		const s = new DictationSession(ondictated);
		await recorded(s);
		const kept = vi.fn();
		s.leave(kept);
		expect(req.signal()?.aborted).toBe(false);
		req.reply({ text: 'buy some milk' });
		await settle();
		expect(kept).toHaveBeenCalledWith('buy some milk');
		expect(ondictated).not.toHaveBeenCalled();
		expect(s.phase).toBe('idle');
	});

	it('drops a recording that still runs when the view is left', async () => {
		const s = new DictationSession(ondictated);
		s.toggle();
		await settle();
		const kept = vi.fn();
		s.leave(kept);
		await settle();
		expect(s.phase).toBe('idle');
		expect(kept).not.toHaveBeenCalled();
		expect(postForm).not.toHaveBeenCalled();
	});

	it('drops a transcript that resolves after cancel', async () => {
		let reply: (r: Reply) => void = () => {};
		postForm.mockImplementationOnce(() => new Promise<Reply>((r) => (reply = r)));
		const s = new DictationSession(ondictated);
		await recorded(s);
		s.cancel();
		reply({ text: 'too late' });
		await settle();
		expect(ondictated).not.toHaveBeenCalled();
		expect(toast.info).not.toHaveBeenCalled();
	});

	it('a late transcript does not end a newer recording', async () => {
		let reply: (r: Reply) => void = () => {};
		postForm.mockImplementationOnce(() => new Promise<Reply>((r) => (reply = r)));
		const s = new DictationSession(ondictated);
		await recorded(s);
		s.cancel();
		s.toggle();
		await settle();
		expect(s.phase).toBe('recording');
		reply({ text: 'too late' });
		await settle();
		expect(s.phase).toBe('recording');
		expect(ondictated).not.toHaveBeenCalled();
		s.cancel();
	});

	it('times out a stalled request: error toast, back to idle', async () => {
		const req = abortableStall();
		const s = new DictationSession(ondictated);
		await recorded(s);
		expect(s.phase).toBe('transcribing');
		vi.advanceTimersByTime(TRANSCRIBE_TIMEOUT_MS);
		await settle();
		expect(req.signal()?.aborted).toBe(true);
		expect(s.phase).toBe('idle');
		expect(toast.error).toHaveBeenCalledTimes(1);
		expect(toast.error.mock.calls[0][0]).toMatch(/too long/i);
		expect(ondictated).not.toHaveBeenCalled();
	});

	it('an empty clip ends idle with "nothing heard", never an error', async () => {
		clip = '';
		const s = new DictationSession(ondictated);
		await recorded(s);
		expect(s.phase).toBe('idle');
		expect(postForm).not.toHaveBeenCalled();
		expect(toast.info).toHaveBeenCalledTimes(1);
		expect(toast.error).not.toHaveBeenCalled();
	});

	it('a silent clip transcribed to nothing ends idle with "nothing heard"', async () => {
		postForm.mockImplementationOnce(async () => ({ text: '  ' }));
		const s = new DictationSession(ondictated);
		await recorded(s);
		expect(s.phase).toBe('idle');
		expect(toast.info).toHaveBeenCalledTimes(1);
		expect(toast.error).not.toHaveBeenCalled();
		expect(ondictated).not.toHaveBeenCalled();
	});
});
