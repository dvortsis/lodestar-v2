// Where a `/…/` pattern ends, for the query bar's highlighter (RX-2). A mirror of the Rust lexer's
// `regex_literal` (crates/search/src/query.rs): the server decides what a query means, this only
// colours the same span it will read as a pattern. The rule: a plain word never renders as a
// pattern, so a pattern starts and ends exactly where a word could.

/** What ends a word, as the lexer splits them (ASCII whitespace, a parenthesis, a quote, `|`). */
const ENDS_WORD = /[\t\n\f\r ()"|]/;
/** What can't follow an opening `/`: whitespace or `)` (a pattern may start with `(` or `|`). */
const NO_START = /[\t\n\f\r )]/;

/**
 * The UTF-16 offset just after the closing `/` of the pattern whose opening `/` is at `open`, or
 * -1 when the slashes don't delimit one and the text is plain words: the opening `/` is followed
 * by whitespace, `)` or the end; there's no closing `/`; the closing one is followed by something
 * that doesn't end a word; or a bare `"` comes first. `\/` and `\"` don't close it. An empty `//`
 * that delimits is still a pattern here: the server reports it as an error at its span.
 */
export function regexEnd(text: string, open: number): number {
	const first = text.charAt(open + 1);
	if (!first || NO_START.test(first)) return -1;
	for (let i = open + 1; i < text.length; i++) {
		const c = text.charAt(i);
		if (c === '/') {
			const next = text.charAt(i + 1);
			return !next || ENDS_WORD.test(next) ? i + 1 : -1;
		}
		if (c === '"') return -1;
		if (c === '\\') i++; // the escaped character, whatever it is, never closes the pattern
	}
	return -1;
}

/** `name:` before a pattern (lower case only, as the server reads it). */
export const REGEX_FIELD = 'name:';
