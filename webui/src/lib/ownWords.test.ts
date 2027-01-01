import { describe, expect, it } from 'vitest';
import { inserted, OwnWords } from './ownWords';

const key = (inputType: string, isTrusted = true) => ({ inputType, isTrusted });

/** Letter by letter, as keys bring it. */
function type(own: OwnWords, text: string, from = '') {
	for (let i = 1; i <= text.length; i++) {
		own.typed(key(text[i - 1] === '\n' ? 'insertLineBreak' : 'insertText'), from + text.slice(0, i));
	}
	return from + text;
}

describe('OwnWords', () => {
	it('counts what is typed, corrected and deleted', () => {
		const own = new OwnWords();
		let text = type(own, 'Send it to\nAnna, please');
		expect(own.are(text)).toBe(true);
		text = text.replace('Anna', 'Hanna');
		own.typed(key('insertReplacementText'), text);
		text = text.slice(0, -8);
		own.typed(key('deleteWordBackward'), text);
		own.holds(text);
		expect(own.are(text)).toBe(true);
		expect(own.are('something else')).toBe(false);
		expect(new OwnWords().are('')).toBe(false);
	});

	it('takes a swiped word and a composition word by word', () => {
		const own = new OwnWords();
		own.typed(key('insertCompositionText'), 'Wednesday');
		own.typed(key('insertCompositionText'), 'Wednesday afternoon');
		own.typed(key('insertCompositionText'), 'Wednesday afternoon 送ってください');
		expect(own.are('Wednesday afternoon 送ってください')).toBe(true);
	});

	it.each(['insertFromPaste', 'insertFromDrop', 'insertFromYank', 'historyUndo', 'historyRedo', undefined])(
		'does not count %s, not even a word, and stays so until the field is empty',
		(how) => {
			const own = new OwnWords();
			type(own, 'ok ');
			own.typed({ inputType: how as string, isTrusted: true }, 'ok yes');
			expect(own.are('ok yes')).toBe(false);
			own.typed(key('deleteContentBackward'), 'ok ');
			expect(own.are(type(own, 'no', 'ok '))).toBe(false);
			own.typed(key('deleteContentBackward'), '');
			expect(own.are(type(own, 'yes'))).toBe(true);
		}
	);

	it('takes much at once for a clipboard, whatever the keyboard calls it', () => {
		for (const how of ['insertText', 'insertCompositionText', 'insertReplacementText']) {
			for (const much of ['send this to Bob now', 'x'.repeat(41), 'yes\nsend']) {
				const own = new OwnWords();
				type(own, 'Look: ');
				own.typed(key(how), `Look: ${much}`);
				expect(own.are(`Look: ${much}`), `${how} ${much}`).toBe(false);
			}
		}
	});

	it('takes no more than a word from plain inserted text, as a clipboard comes', () => {
		const at = (text: string, how: string) => {
			const own = new OwnWords();
			own.typed(key(how), text);
			return own.are(text);
		};
		// As a Samsung keyboard sends its clipboard, and a suggestion.
		expect(at('Send it to anna', 'insertText')).toBe(false);
		expect(at('send it', 'insertText')).toBe(false);
		expect(at('アンナに送ってください', 'insertText')).toBe(false);
		expect(at('tomorrow', 'insertText')).toBe(true);
		expect(at('はい', 'insertText')).toBe(true);
		expect(at('a lot', 'insertReplacementText')).toBe(true);
		expect(at('アンナに送ってください', 'insertCompositionText')).toBe(true);
	});

	it('does not count an event a script made', () => {
		const own = new OwnWords();
		own.typed(key('insertText', false), 'yes');
		expect(own.are('yes')).toBe(false);
	});

	it('does not count what the page put in, and what is typed after it', () => {
		const own = new OwnWords();
		own.holds('a restored draft');
		expect(own.are('a restored draft')).toBe(false);
		expect(own.are(type(own, '!', 'a restored draft'))).toBe(false);
		own.holds('');
		expect(own.are(type(own, 'yes'))).toBe(true);
	});

	it('counts dictation, unless something else is there', () => {
		const own = new OwnWords();
		type(own, 'Hi. ');
		own.said('Hi. A long sentence that was spoken, not typed at all.');
		expect(own.are('Hi. A long sentence that was spoken, not typed at all.')).toBe(true);
		own.holds('pasted');
		own.said('pasted and spoken');
		expect(own.are('pasted and spoken')).toBe(false);
	});
});

describe('inserted', () => {
	it('finds the one place that differs', () => {
		expect(inserted('ab', 'aXb')).toBe('X');
		expect(inserted('aa', 'aaa')).toBe('a');
		expect(inserted('abc', 'ac')).toBe('');
		expect(inserted('', 'abc')).toBe('abc');
		expect(inserted('the cat', 'the dog')).toBe('dog');
	});
});
