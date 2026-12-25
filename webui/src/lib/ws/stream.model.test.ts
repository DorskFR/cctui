import { describe, expect, it } from 'vitest';
import type { AgentEvent } from '@bindings/AgentEvent';
import { USER_PREFIX } from './frames';
import { SessionStreams } from './stream';

type Sent = { turn: string; text: string; ts: number; echoed: boolean; stored: boolean };

/** A user who sends, a server that confirms each message twice, and the page. */
class World {
	private clock = 0;
	sent: Sent[] = [];
	/** Sent, and neither confirmed nor taken back. */
	pending: Sent[] = [];
	/** Received, each once. */
	received: AgentEvent[] = [];
	heard: AgentEvent[] = [];
	page = new SessionStreams();

	constructor() {
		this.page.onStream('s', (e) => void this.heard.push(e));
	}
	private send(text: string) {
		const m = { turn: `t${++this.clock}`, text, ts: this.clock, echoed: false, stored: false };
		this.sent.push(m);
		this.pending.push(m);
		this.page.recordOptimistic('s', this.shown(m));
	}
	private shown(m: Sent): AgentEvent {
		return { type: 'reply', content: m.text, ts: m.ts, turn_id: m.turn };
	}
	private receive(e: AgentEvent) {
		this.received.push(e);
		this.page.appendEvent('s', e);
	}
	private confirm(m: Sent | undefined, form: 'echoed' | 'stored', turn_id = m?.turn, text = m?.text) {
		if (!m) return;
		m[form] = true;
		const ts = ++this.clock;
		this.pending = this.pending.filter((p) => p !== m);
		if (form === 'echoed') this.receive({ type: 'reply', content: text, ts, turn_id } as AgentEvent);
		else this.receive({ type: 'text', content: `${USER_PREFIX} ${text}`, meta: false, ts, turn_id });
	}

	/** Confirmed already, while another waits with the same text: nothing tells the two apart. */
	private ambiguous(m: Sent) {
		return !this.pending.includes(m) && this.pending.some((p) => p.text === m.text);
	}
	/** The daemon stamps every user line with the id of the newest message. */
	private misnamed(form: 'echoed' | 'stored') {
		const m = this.sent.find((x) => !x[form]);
		const newest = this.sent.at(-1);
		if (!m || !newest || this.ambiguous(m) || (m !== newest && m.text === newest.text)) return;
		this.confirm(m, form, newest.turn);
	}

	readonly steps: Record<string, () => void> = {
		'send ok': () => this.send('ok'),
		'send go': () => this.send('go'),
		echo: () => this.confirm(this.sent.find((m) => !m.echoed), 'echoed'),
		stored: () => this.confirm(this.sent.find((m) => !m.stored), 'stored'),
		'stored with a picture': () => {
			const m = this.sent.find((x) => !x.stored);
			this.confirm(m, 'stored', m?.turn, `[Image #1] ${m?.text}`);
		},
		'stored without its id': () => {
			const m = this.sent.find((x) => !x.stored);
			if (m && !this.ambiguous(m)) this.confirm(m, 'stored', '');
		},
		'echo with the newest id': () => this.misnamed('echoed'),
		'stored with the newest id': () => this.misnamed('stored'),
		'agent speaks': () => this.receive({ type: 'text', content: 'ok', meta: false, ts: ++this.clock }),
		'last frame again': () => {
			const last = this.received.at(-1);
			if (last) this.page.appendEvent('s', { ...last });
		},
		'take the newest back': () => {
			const m = this.pending.pop();
			if (m) this.page.dropOptimistic('s', m.ts);
		}
	};

	wrong(): boolean {
		const list = (events: AgentEvent[]) => events.map((e) => `${e.type}${e.ts}`).join();
		return (
			list(this.page.bufferedEvents('s')) !== list([...this.received, ...this.pending.map((m) => this.shown(m))]) ||
			list(this.heard) !== list(this.received) ||
			this.page.bufferedEvents('other').length > 0
		);
	}
}

/**
 * Whatever the order of messages sent, taken back, echoed and stored: a view that opens now gets
 * every received event once and in order, then the messages the server has not confirmed, also when
 * two of them say the same, when a confirmation carries the id of a newer message, or when
 * its text was changed on the way. Bound: every history of five steps. Assumes that the server confirms in
 * the order sent.
 */
describe('the live events of a session', () => {
	it('keep what was received and what still waits, after any history', () => {
		const names = Object.keys(new World().steps);
		const wrong: string[] = [];
		const length = 5;
		const cases = names.length ** length;
		for (let n = 0; n < cases && wrong.length < 5; n++) {
			const world = new World();
			const history: string[] = [];
			for (let i = 0, rest = n; i < length; i++, rest = Math.floor(rest / names.length)) {
				const name = names[rest % names.length];
				history.push(name);
				world.steps[name]();
			}
			if (world.wrong()) wrong.push(`${history.join(', ')}: ${JSON.stringify(world.page.bufferedEvents('s'))}`);
		}
		expect(wrong).toEqual([]);
		console.info(`akashi: {"cases": ${cases}, "complete": true}`);
	});
});
