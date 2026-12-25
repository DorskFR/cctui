/** What each voice bubble says at the moment, and what the user said last. */

export type TalkEvent =
	| { type: 'said'; session: string; text: string }
	| { type: 'speaks'; session: string; text: string }
	| { type: 'silent' }
	| { type: 'hold'; session: string; text: string; ms: number }
	| { type: 'ask'; session: string; text: string; sessions: string[] }
	| { type: 'settled' }
	/** A question is over without an answer. */
	| { type: 'closed' }
	| { type: 'waiting'; sessions: string[] }
	| { type: 'queued'; sessions: string[] }
	| { type: 'superseded'; from: string; to: string };

export type Speech =
	| { kind: 'speaks'; text: string }
	| { kind: 'hold'; ms: number }
	| { kind: 'ask'; text: string; sessions: string[] };

/** How long the last words stay once all is said. */
export const LINGER_MS = 2500;
/** How long the user's words stay once they were sent. */
export const SENT_MS = 2000;
/** And at most, if nothing says that they were. */
export const SAID_MS = 6000;

/** The user's own words and the session they go to. */
export type Words = { session: string; text: string };

export class VoiceTalk {
	session = $state<string | null>(null);
	speech = $state<Speech | null>(null);
	words = $state<Words | null>(null);
	waiting = $state<readonly string[]>([]);
	/** Those who speak up once it is quiet. */
	queued = $state<readonly string[]>([]);
	private timer: ReturnType<typeof setTimeout> | null = null;
	private wordsTimer: ReturnType<typeof setTimeout> | null = null;

	on(e: TalkEvent) {
		switch (e.type) {
			case 'said':
				// New words settle what was asked about the ones before.
				if (this.speech && this.speech.kind !== 'speaks') this.hush();
				this.say({ session: e.session, text: e.text }, SAID_MS);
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
				this.say({ session: e.session, text: e.text });
				this.show(e.session, { kind: 'hold', ms: e.ms });
				break;
			case 'ask':
				this.say(null);
				this.show(e.session, { kind: 'ask', text: e.text, sessions: e.sessions });
				break;
			case 'settled':
				if (this.speech?.kind === 'hold') this.hush();
				if (this.words) this.say(this.words, SENT_MS);
				break;
			case 'closed':
				if (this.speech?.kind === 'ask') this.hush();
				break;
			case 'waiting':
				this.waiting = e.sessions;
				break;
			case 'queued':
				this.queued = e.sessions;
				break;
			case 'superseded':
				if (this.session === e.from) this.session = e.to;
				if (this.words?.session === e.from) this.words = { ...this.words, session: e.to };
				this.waiting = this.waiting.map((id) => (id === e.from ? e.to : id));
				break;
		}
	}

	close() {
		this.hush();
		this.say(null);
	}

	clear() {
		this.close();
		this.waiting = [];
		this.queued = [];
	}

	private hush() {
		this.stop();
		this.session = null;
		this.speech = null;
	}

	private say(words: Words | null, ms?: number) {
		if (this.wordsTimer) clearTimeout(this.wordsTimer);
		this.words = words;
		this.wordsTimer = words && ms ? setTimeout(() => this.say(null), ms) : null;
	}

	private show(session: string, speech: Speech) {
		// A question on screen is not covered by what cctui says about it.
		if (this.speech?.kind === 'ask' && speech.kind === 'speaks') return;
		this.stop();
		this.session = session;
		this.speech = speech;
	}

	private fade(ms: number) {
		this.stop();
		this.timer = setTimeout(() => this.hush(), ms);
	}

	private stop() {
		if (this.timer) clearTimeout(this.timer);
		this.timer = null;
	}
}
