// RX-2 / UI review 02 §5.2 (P10): no autocomplete inside a `/…/` pattern, whose text is a pattern,
// not words or fields.
import { tokenize } from './tokenize';

/** The caret (UTF-16) is inside a pattern: past its opening `/` and before its closing one. */
export const caretInPattern = (text: string, caret: number) =>
	tokenize(text).some((t) => t.kind === 'regex' && t.from < caret && caret < t.to);
