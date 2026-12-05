// RX-2 / UI review 02 §5.2 (P10): no autocomplete inside a `/…/` pattern, and no error for one still
// being typed. A pattern's text is a pattern, not words or fields.
import { tokenize } from './tokenize';

/** What may come right before a pattern's opening `/`: a token start (as the lexer reads it). */
const BEFORE = /[\t\n\f\r ()|!-]/;
/** What can't follow an opening `/` (`regex.ts`'s rule). */
const NO_START = /[\t\n\f\r )]/;

/**
 * The opening `/` of a pattern the caret is still typing (no closing `/` yet before the caret, as in
 * `/S0[1-9` or `name:/(720|1080`), else -1. Unclosed, the server reads it as words, so a parse error
 * in it is the pattern being typed, not a mistake yet.
 */
export function openPattern(text: string, caret: number): number {
	for (let i = 0; i < caret; i++) {
		if (text.charAt(i) !== '/') continue;
		const start = i === 0 || BEFORE.test(text.charAt(i - 1)) || text.slice(0, i).endsWith('name:');
		if (!start || NO_START.test(text.charAt(i + 1) || 'x')) continue;
		let j = i + 1;
		for (; j < caret; j++) {
			const c = text.charAt(j);
			if (c === '/' || c === '"') break;
			if (c === '\\') j++;
		}
		if (j >= caret) return i;
		i = j; // closed, or made words by a quote: carry on after it
	}
	return -1;
}

/** The caret (UTF-16) is inside a pattern: a closed one, or one still being typed. */
export const caretInPattern = (text: string, caret: number) =>
	tokenize(text).some((t) => t.kind === 'regex' && t.from < caret && caret < t.to) ||
	openPattern(text, caret) >= 0;
