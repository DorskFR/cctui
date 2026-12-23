import { isAnsweredInTranscript, pairAskAnswers } from './askAnswer';
import type { ConversationStream } from './stream.svelte';
import type { Line } from './types';

/** A prompt replayed after its answer landed (resubscribe, reconnect) would
 *  put the form back under its own answered record. */
export function askIsOpen(stream: ConversationStream, lines: Line[]): boolean {
	if (!stream.ask) return false;
	const q = stream.liveAskQuestions?.[0]?.question;
	return !q || !isAnsweredInTranscript(lines, pairAskAnswers(lines), q);
}

/** How many things in this session wait for the user. */
export function openPromptCount(stream: ConversationStream, lines: Line[]): number {
	return (
		(askIsOpen(stream, lines) ? 1 : 0) +
		(stream.plan ? 1 : 0) +
		stream.perms.length +
		(stream.userActions ?? []).filter((a) => a.status === 'open').length
	);
}
