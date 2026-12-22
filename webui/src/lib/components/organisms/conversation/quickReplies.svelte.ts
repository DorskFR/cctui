import type { AgentEvent } from '@bindings/AgentEvent';
import type { SessionListItem } from '@bindings/SessionListItem';
import { USER_PREFIX } from '#lib/ws/frames.ts';
import type { ConversationStream } from './stream.svelte';
import { asksYesNo } from './yesNoQuestion';

export interface QuickReplyInputs {
	session: () => Pick<SessionListItem, 'status' | 'bucket' | 'ended_at'>;
	/** The transcript unfiltered: a hidden line still follows the question. */
	events: () => readonly AgentEvent[];
	stream: Pick<ConversationStream, 'working' | 'answering' | 'ask' | 'plan' | 'perms' | 'pendingReplies'>;
	/** A prompt sits in the harness queue, or a follow-up is taking over. */
	busy: () => boolean;
	composer: () => { isIdle: () => boolean; quickReply: (text: string) => void } | undefined;
}

type TextEvent = Extract<AgentEvent, { type: 'text' }>;

function trailsTurn(e: AgentEvent): boolean {
	if (e.type === 'heartbeat' || e.type === 'turn_end' || e.type === 'turn_summary') return true;
	if (e.type !== 'text') return false;
	if (e.kind === 'queue_op') return !!e.operation && e.operation !== 'queued';
	return e.kind === 'turn_annotation' || !e.content.trim();
}

/** The assistant prose that closes the transcript, or null when anything else does. */
export function closingProse(events: readonly AgentEvent[]): TextEvent | null {
	const e = events.findLast((ev) => !trailsTurn(ev));
	if (e?.type !== 'text' || e.kind || e.meta || e.degraded) return null;
	return e.content.startsWith(USER_PREFIX) ? null : e;
}

export class QuickReplies {
	readonly #in: QuickReplyInputs;
	#answered = $state<string | null>(null);

	constructor(inputs: QuickReplyInputs) {
		this.#in = inputs;
	}

	readonly #question = $derived.by(() => {
		const e = closingProse(this.#in.events());
		return e && asksYesNo(e.content) ? `${e.ts}|${e.content}` : null;
	});

	readonly #waiting = $derived.by(() => {
		const s = this.#in.session();
		const { stream } = this.#in;
		return (
			(s.status === 'new' || s.status === 'active' || s.status === 'inactive') &&
			!s.ended_at &&
			(s.bucket ?? 'working') !== 'working' &&
			!stream.working &&
			!stream.answering &&
			!stream.ask &&
			!stream.plan &&
			stream.perms.length === 0 &&
			stream.pendingReplies.size === 0 &&
			!this.#in.busy()
		);
	});

	readonly shown = $derived.by(
		() =>
			this.#question !== null &&
			this.#question !== this.#answered &&
			this.#waiting &&
			this.#in.composer()?.isIdle() === true
	);

	reply = (text: string) => {
		if (!this.shown) return;
		this.#answered = this.#question;
		this.#in.composer()?.quickReply(text);
	};
}
