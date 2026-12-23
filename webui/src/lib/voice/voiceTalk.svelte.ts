/** What each voice bubble says at the moment. */

export type TalkEvent =
	| { type: 'said'; session: string; text: string }
	| { type: 'speaks'; session: string; text: string }
	| { type: 'silent' }
	| { type: 'hold'; session: string; text: string; ms: number }
	| { type: 'ask'; session: string; text: string; sessions: string[] }
	| { type: 'settled' }
	| { type: 'waiting'; sessions: string[] }
	| { type: 'superseded'; from: string; to: string };

export type Speech =
	| { kind: 'said' | 'speaks'; text: string }
	| { kind: 'hold'; text: string; ms: number }
	| { kind: 'ask'; text: string; sessions: string[] };

/** How long the last words stay once all is said. */
export const LINGER_MS = 2500;
/** What the user said stays until the answer, at most this long. */
export const SAID_MS = 6000;

export class VoiceTalk {
	session = $state<string | null>(null);
	speech = $state<Speech | null>(null);
	waiting = $state<readonly string[]>([]);
	private timer: ReturnType<typeof setTimeout> | null = null;

	on(e: TalkEvent) {
		switch (e.type) {
			case 'said':
				this.show(e.session, { kind: 'said', text: e.text }, SAID_MS);
				break;
			case 'speaks': {
				const last = this.session === e.session && this.speech?.kind === 'speaks' ? `${this.speech.text} ` : '';
				this.show(e.session, { kind: 'speaks', text: last + e.text });
				break;
			}
			case 'silent':
				if (this.speech?.kind === 'speaks') this.fade(LINGER_MS);
				break;
			case 'hold':
				this.show(e.session, { kind: 'hold', text: e.text, ms: e.ms });
				break;
			case 'ask':
				this.show(e.session, { kind: 'ask', text: e.text, sessions: e.sessions });
				break;
			case 'settled':
				if (this.speech?.kind === 'hold') this.show(this.session, { kind: 'said', text: this.speech.text }, SAID_MS);
				break;
			case 'waiting':
				this.waiting = e.sessions;
				break;
			case 'superseded':
				if (this.session === e.from) this.session = e.to;
				this.waiting = this.waiting.map((id) => (id === e.from ? e.to : id));
				break;
		}
	}

	close() {
		this.stop();
		this.session = null;
		this.speech = null;
	}

	clear() {
		this.close();
		this.waiting = [];
	}

	private show(session: string | null, speech: Speech, ms?: number) {
		// A question on screen is not covered by what cctui says about it.
		if (this.speech?.kind === 'ask' && speech.kind === 'speaks') return;
		this.stop();
		this.session = session;
		this.speech = speech;
		if (ms) this.fade(ms);
	}

	private fade(ms: number) {
		this.stop();
		this.timer = setTimeout(() => this.close(), ms);
	}

	private stop() {
		if (this.timer) clearTimeout(this.timer);
		this.timer = null;
	}
}
