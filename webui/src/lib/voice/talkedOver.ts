import type { VoiceClientMsg } from '@bindings/VoiceClientMsg';

type Report = Extract<VoiceClientMsg, { type: 'talked_over' }>;

/** Talking over a reply for longer than this and not stopping it is worth a
 *  line in the server's log. */
export const MISSED_MS = 1000;

const thousandths = (level: number) => Math.round(level * 1000);

/** Adds up what somebody says over a reply that goes on. Numbers, never words. */
export class TalkedOver {
	private talked = 0;
	private over = 0;
	private counted = 0;
	private heard = 0;
	private reply = 0;

	/** One frame of speech that is not the reply's echo. `over`: louder than
	 *  that echo; `counted`: how much has counted as talking over by now. */
	frame(ms: number, { heard, reply, over, counted }: { heard: number; reply: number; over: boolean; counted: number }) {
		this.talked += ms;
		if (over) this.over += ms;
		this.counted = Math.max(this.counted, counted);
		this.heard += heard * ms;
		this.reply += reply * ms;
	}

	report(on: boolean, neededMs: number, echo: number | null): Report | null {
		const { talked } = this;
		if (talked < MISSED_MS) return null;
		return {
			type: 'talked_over',
			reason: !on ? 'off' : this.over * 2 < talked ? 'too_quiet' : 'too_short',
			talked_ms: Math.round(talked),
			counted_ms: Math.round(this.counted),
			needed_ms: neededMs,
			heard: thousandths(this.heard / talked),
			reply: thousandths(this.reply / talked),
			...(echo !== null && { echo: thousandths(echo) })
		};
	}
}
