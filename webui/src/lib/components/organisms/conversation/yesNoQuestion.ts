const FENCE = /^\s*(?:```|~~~)/;
const LIST_ITEM = /^\s*(?:[-*+]|\d+[.)])\s+/;
const HEADING = /^#{1,6}\s+/;
const MAX_QUESTION = 300;

/** What "Can I …" asks for itself in French: a yes hands nothing over. */
const FRENCH_REQUEST = "(?! (?:(?:te|vous|en) |t['’])?(?:aider|avoir|connaître|demander|savoir|voir)(?![^\\s,?]))";

const OPENERS = [
	'(?:should|shall) (?:i|we)',
	'(?:do you )?want (?:me|us) to',
	'do you want to',
	'would you like(?: (?:me |us )?to|(?! [^?]*,))',
	'(?:is it |are you )?(?:ok|okay|fine|alright) (?:to|if (?:i|we)|for me to|with me)',
	'(?:can|may|could) i(?! (?:(?:please|also|just) )?(?:get|have|ask|see|know|help)(?![^\\s,?]))',
	'(?:are you )?ready (?:to|for me to)',
	'(?:dois|devrais)-je',
	`puis-je${FRENCH_REQUEST}`,
	`est-ce que je (?:dois|peux${FRENCH_REQUEST})`,
	'(?:veux-tu|voulez-vous|souhaites-tu|souhaitez-vous|tu veux|vous voulez) que (?:je|nous)',
	'prête?s? à'
].join('|');
const OPENER = new RegExp(
	`(?:^(?:(?:so|and|now|then|also|but|alors|donc|et)[,\\s]+)?|[,:;—–]\\s+(?:(?:so|then|alors|donc)\\s+)?|\\s[-—–]\\s+)(?:${OPENERS})(?=[\\s,?])`
);

const WH = '(?:what|which|how|why|where|when|who|whom|whose|(?:l[ea]s?)?quel(?:le)?s?|quoi|comment|pourquoi|où|quand|qui|combien)';
const OPEN_QUESTION = new RegExp(`^(?:(?:so|and|but|now|alors|donc|et)[,\\s]+)?(?:${WH}|que|qu['’]\\S+)(?=['’\\s,?])`);
const PREPOSITION = "(?:at|by|for|from|in|on|to|under|until|with|à|avec|dans|de|depuis|jusqu['’]à|par|pour|sous)";
// Dashes and brackets often stand without a space: "it—and when?", "it (or wait)?".
const SECOND_QUESTION = new RegExp(
	`(?:(?:\\s|[(;:—–-])(?:and|so|et)\\s+|[,;:(—–]\\s*)(?:${PREPOSITION}\\s+)?${WH}(?=['’\\s,?)])`
);
const ALTERNATIVE = /(?:^|[\s,;:(/—–-])(?:or|ou|either|vs\.?|versus|which|whichever)(?=[\s,?)/])|\s\/\s/;
/** A question anywhere in a line, not only at its end; a lone mark in a table cell is none. */
const ASKS = /(?:^|[^\s|(]\s?)\?[?!)]*(?:[\s—–]|$)|？/;
/** A yes to these leaves open what is wanted. */
const OFFER = new RegExp(
	[
		'\\b(?:anything|something) else\\b',
		'\\b(?:add|adjust|change|clarify|do|explain|tweak) anything\\b',
		'\\b(?:like|make|want) any (?:other |further |more )?(?:changes|adjustments|edits|tweaks)\\b',
		'\\b(?:autre|quelque) chose\\b'
	].join('|')
);

/** Code spans and URLs become opaque words, so what is inside never reads as
 *  the question; emphasis marks go. */
function plain(line: string): string {
	return line
		.replace(/(`+)[^`]+\1/g, 'CODE')
		.replace(/\[([^\]]*)\]\([^)\s]*\)/g, '$1')
		.replace(/https?:\/\/\S*[^\s?.,!)*_]/g, 'URL')
		.replace(/\*+|~~/g, '')
		.replace(/(^|[\s(])_+(?=\S)/g, '$1')
		.replace(/_+(?=$|[\s?.!,)])/g, '')
		.trim();
}

interface Prose {
	/** Every line that is neither code nor a quote. */
	lines: string[];
	/** The paragraph closing the message, empty when something else closes it. */
	last: string;
}

function prose(markdown: string): Prose {
	const lines: string[] = [];
	let last: string[] = [];
	let fenced = false;
	let gap = false;
	for (const raw of markdown.trimEnd().split(/\r?\n/)) {
		const fence = FENCE.test(raw);
		if (fence) fenced = !fenced;
		if (fence || fenced) {
			last = [];
			gap = true;
			continue;
		}
		if (!raw.trim()) {
			gap = true;
			continue;
		}
		if (/^\s*>/.test(raw)) {
			// An unmarked line right below still belongs to the quote.
			last = ['>'];
			gap = false;
			continue;
		}
		if (gap) last = [];
		gap = false;
		const text = plain(raw.replace(LIST_ITEM, '').replace(HEADING, ''));
		lines.push(text);
		if (LIST_ITEM.test(raw) || /^(?: {2}|\t|\|)/.test(raw) || HEADING.test(raw)) last = [];
		else last.push(text);
	}
	return { lines, last: last[0] === '>' ? '' : last.join(' ') };
}

/** Whether `markdown` ends on one question that a bare "Yes" or "No" answers.
 *  Errs towards false: a missing shortcut costs a word of typing, a wrong one
 *  sends an answer to something that was not asked. */
export function asksYesNo(markdown: string): boolean {
	const { lines, last } = prose(markdown);
	if (!/[^\s?!]\s?\?$/.test(last) || last.indexOf('?') !== last.length - 1) return false;
	if (lines.filter((l) => ASKS.test(l)).length !== 1) return false;
	const question = (last.split(/[.!…]["'’”)]*\s+/).at(-1) ?? '')
		.toLowerCase()
		.replace(/\s+/g, ' ')
		.replace(/,? (?:or not|ou non|ou pas) ?\?$/, '?');
	return (
		question.length <= MAX_QUESTION &&
		OPENER.test(question) &&
		!OPEN_QUESTION.test(question) &&
		!SECOND_QUESTION.test(question) &&
		!ALTERNATIVE.test(question) &&
		!OFFER.test(question) &&
		!/["“”«»]/.test(question.slice(-2))
	);
}
