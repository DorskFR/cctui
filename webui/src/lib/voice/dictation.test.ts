import { afterEach, describe, expect, it, vi } from 'vitest';
import { Dictation, METER_RESUME_MS, SPEECH_RMS } from './dictation';
import { isDictating } from './playback';
import { WHISPER_RMS } from './whisper';

const { wake } = vi.hoisted(() => ({ wake: vi.fn() }));
vi.mock('#lib/api.ts', () => ({ api: {} }));
vi.mock('./wakeSpeech', () => ({ wakeSpeech: wake }));

function stubMic() {
	const track = { stop: vi.fn() };
	let grant: () => void = () => {};
	const asked: MediaStreamConstraints[] = [];
	const recorders: { start: ReturnType<typeof vi.fn> }[] = [];
	vi.stubGlobal('navigator', {
		mediaDevices: {
			getUserMedia: (c: MediaStreamConstraints) => {
				asked.push(c);
				return new Promise((r) => (grant = () => r({ getTracks: () => [track] })));
			}
		}
	});
	vi.stubGlobal(
		'MediaRecorder',
		Object.assign(
			function (this: { start: unknown; stop: unknown; state: string }) {
				this.start = vi.fn(() => (this.state = 'recording'));
				this.stop = vi.fn(() => (this.state = 'inactive'));
				this.state = 'inactive';
				recorders.push(this as never);
			},
			{ isTypeSupported: () => false }
		)
	);
	return { track, recorders, asked, grant: () => grant() };
}

describe('Dictation', () => {
	afterEach(() => {
		vi.unstubAllGlobals();
		wake.mockClear();
	});

	it('never records when cancelled before the microphone opens', async () => {
		const mic = stubMic();
		const d = new Dictation();
		const started = d.start();
		d.cancel();
		mic.grant();
		await started;
		expect(d.recording).toBe(false);
		expect(mic.recorders).toHaveLength(0);
		expect(mic.track.stop).toHaveBeenCalled();
		expect(wake).not.toHaveBeenCalled();
	});

	it('records once the microphone opens, and has it to itself meanwhile', async () => {
		const mic = stubMic();
		const d = new Dictation();
		expect(isDictating()).toBe(false);
		const started = d.start();
		expect(isDictating()).toBe(true);
		mic.grant();
		await started;
		expect(d.recording).toBe(true);
		expect(wake, 'the model loads while one speaks').toHaveBeenCalledTimes(1);
		d.cancel();
		expect(isDictating()).toBe(false);
		expect(mic.track.stop).toHaveBeenCalled();
	});

	it('keeps one microphone open when cancelled and begun again before the first opened', async () => {
		stubMic();
		const grants: (() => { stop: ReturnType<typeof vi.fn> })[] = [];
		const getUserMedia = () =>
			new Promise((resolve) =>
				grants.push(() => {
					const track = { stop: vi.fn() };
					resolve({ getTracks: () => [track] });
					return track;
				})
			);
		vi.stubGlobal('navigator', { mediaDevices: { getUserMedia } });
		const d = new Dictation();
		const first = d.start();
		d.cancel();
		const second = d.start();
		const [one, two] = grants.map((grant) => grant());
		await Promise.all([first, second]);
		expect([one.stop.mock.calls.length, two.stop.mock.calls.length, d.recording]).toEqual([1, 0, true]);
		expect(isDictating()).toBe(true);
		d.cancel();
		expect(two.stop).toHaveBeenCalledOnce();
		expect(isDictating()).toBe(false);
	});

	it('opens the microphone picked in settings', async () => {
		const mic = stubMic();
		const d = new Dictation(() => ({ micId: 'headset' }));
		const started = d.start();
		mic.grant();
		await started;
		expect(mic.asked[0].audio).toMatchObject({ deviceId: { ideal: 'headset' }, echoCancellation: true });
		d.cancel();
	});
});

function stubAudio(level: number) {
	const closed = vi.fn(async () => {});
	vi.stubGlobal(
		'AudioContext',
		function (this: Record<string, unknown>) {
			this.state = 'running';
			this.resume = async () => {};
			this.close = closed;
			this.createAnalyser = () => ({
				fftSize: 0,
				getFloatTimeDomainData: (f: Float32Array) => f.fill(level)
			});
			this.createMediaStreamSource = () => ({ connect: () => {} });
		}
	);
	return { closed };
}

describe('Dictation speech meter', () => {
	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
	});

	async function opened(level: number | null) {
		vi.useFakeTimers();
		const mic = stubMic();
		const audio = level === null ? null : stubAudio(level);
		const d = new Dictation();
		const started = d.start();
		mic.grant();
		await started;
		return { d, audio };
	}

	it('hears nothing while the room is quiet', async () => {
		const { d } = await opened(SPEECH_RMS / 4);
		vi.advanceTimersByTime(1000);
		expect(d.heard).toBe(false);
		d.cancel();
	});

	it('hears a voice once the level stays up', async () => {
		const { d, audio } = await opened(SPEECH_RMS * 4);
		expect(d.heard).toBe(false);
		vi.advanceTimersByTime(300);
		expect(d.heard).toBe(true);
		d.cancel();
		expect(audio?.closed).toHaveBeenCalled();
	});

	it('tells a whisper from a voice, and both from a quiet room', async () => {
		for (const [level, whisper, voice] of [
			[WHISPER_RMS / 4, false, false],
			[WHISPER_RMS * 1.5, true, false],
			[SPEECH_RMS * 1.5, true, true]
		] as const) {
			const { d } = await opened(level);
			vi.advanceTimersByTime(300);
			expect([d.heardWhisper, d.heard]).toEqual([whisper, voice]);
			d.cancel();
		}
	});

	it('exposes the input level and reports every meter tick', async () => {
		vi.useFakeTimers();
		const mic = stubMic();
		stubAudio(0.1);
		const onlevel = vi.fn();
		const d = new Dictation(() => ({}), onlevel);
		const started = d.start();
		mic.grant();
		await started;
		expect(d.level).toBe(0);
		vi.advanceTimersByTime(200);
		expect(onlevel).toHaveBeenCalledTimes(4);
		expect(onlevel.mock.calls[0][0]).toBeCloseTo(0.1);
		expect(d.level).toBeCloseTo(0.1);
		d.cancel();
		expect(d.level).toBeNull();
	});

	it('has no level where it cannot be read', async () => {
		const { d } = await opened(null);
		expect(d.level).toBeNull();
		d.cancel();
	});

	it('counts as heard where the level cannot be read', async () => {
		const { d } = await opened(null);
		expect(d.heard).toBe(true);
		d.cancel();
	});
});

describe('Dictation stop', () => {
	afterEach(() => vi.unstubAllGlobals());

	async function opened() {
		const mic = stubMic();
		const d = new Dictation();
		const started = d.start();
		mic.grant();
		await started;
		type Rec = { state: string; stop: ReturnType<typeof vi.fn>; onstop?: () => void };
		return { d, rec: mic.recorders[0] as unknown as Rec };
	}

	it('settles when the recorder already stopped by itself', async () => {
		const { d, rec } = await opened();
		rec.state = 'inactive';
		await expect(d.stop()).resolves.toBe('');
		expect(rec.stop).not.toHaveBeenCalled();
	});

	it('listens for the stop before asking for it', async () => {
		const { d, rec } = await opened();
		rec.stop.mockImplementation(() => {
			rec.state = 'inactive';
			rec.onstop?.();
		});
		await expect(d.stop()).resolves.toBe('');
	});

	it('settles on abort when the recorder never reports its stop', async () => {
		const { d } = await opened();
		const ctl = new AbortController();
		const stopped = d.stop(ctl.signal);
		ctl.abort();
		await expect(stopped).resolves.toBe('');
	});
});

describe('Dictation meter context', () => {
	const flush = async () => {
		for (let i = 0; i < 10; i++) await Promise.resolve();
	};
	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
	});

	function stubContext(state: 'running' | 'suspended', level = 0.1) {
		const made: Record<string, unknown>[] = [];
		const sources = vi.fn(() => ({ connect: () => {} }));
		let wake: () => void = () => {};
		vi.stubGlobal(
			'AudioContext',
			function (this: Record<string, unknown>) {
				this.state = state;
				this.resume = vi.fn(() => new Promise<void>((r) => (wake = r)));
				this.close = vi.fn(async () => {});
				this.createAnalyser = () => ({
					fftSize: 0,
					getFloatTimeDomainData: (f: Float32Array) => f.fill(level)
				});
				this.createMediaStreamSource = sources;
				made.push(this);
			}
		);
		const run = () => {
			for (const c of made) c.state = 'running';
			wake();
		};
		return { made, sources, run };
	}

	it('creates and resumes the context inside the tap, before the microphone opens', () => {
		stubMic();
		const audio = stubContext('running');
		const d = new Dictation();
		void d.start();
		expect(audio.made).toHaveLength(1);
		expect(audio.made[0].resume).toHaveBeenCalledTimes(1);
		d.cancel();
		expect(audio.made[0].close).toHaveBeenCalled();
	});

	it('records unmetered when the context stays suspended: no source node on the mic', async () => {
		vi.useFakeTimers();
		const mic = stubMic();
		const audio = stubContext('suspended');
		const onlive = vi.fn();
		const d = new Dictation(() => ({}), undefined, onlive);
		const started = d.start();
		mic.grant();
		await started;
		expect(mic.recorders[0].start).toHaveBeenCalled();
		vi.advanceTimersByTime(METER_RESUME_MS);
		await flush();
		expect(audio.sources).not.toHaveBeenCalled();
		expect(audio.made[0].close).toHaveBeenCalled();
		expect(d.recording).toBe(true);
		expect(d.level).toBeNull();
		expect(d.heard).toBe(true);
		expect(onlive).toHaveBeenCalledTimes(1);
		d.cancel();
	});

	it('meters once a context that started suspended resumes in time', async () => {
		vi.useFakeTimers();
		const mic = stubMic();
		const audio = stubContext('suspended');
		const d = new Dictation();
		const started = d.start();
		mic.grant();
		await started;
		expect(audio.sources).not.toHaveBeenCalled();
		audio.run();
		await flush();
		expect(audio.sources).toHaveBeenCalledTimes(1);
		expect(d.level).toBe(0);
		d.cancel();
	});

	it('is live on the first frame with sound, not on digital silence', async () => {
		vi.useFakeTimers();
		const mic = stubMic();
		let level = 0;
		vi.stubGlobal(
			'AudioContext',
			function (this: Record<string, unknown>) {
				this.state = 'running';
				this.resume = async () => {};
				this.close = async () => {};
				this.createAnalyser = () => ({ fftSize: 0, getFloatTimeDomainData: (f: Float32Array) => f.fill(level) });
				this.createMediaStreamSource = () => ({ connect: () => {} });
			}
		);
		const onlive = vi.fn();
		const d = new Dictation(() => ({}), undefined, onlive);
		const started = d.start();
		mic.grant();
		await started;
		vi.advanceTimersByTime(500);
		expect(onlive).not.toHaveBeenCalled();
		level = 0.001;
		vi.advanceTimersByTime(100);
		expect(onlive).toHaveBeenCalledTimes(1);
		d.cancel();
	});

	it('is live as soon as it records where the level cannot be read', async () => {
		const mic = stubMic();
		const onlive = vi.fn();
		const d = new Dictation(() => ({}), undefined, onlive);
		const started = d.start();
		expect(onlive).not.toHaveBeenCalled();
		mic.grant();
		await started;
		expect(onlive).toHaveBeenCalledTimes(1);
		d.cancel();
	});
});
