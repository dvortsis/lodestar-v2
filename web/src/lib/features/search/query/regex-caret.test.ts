import { describe, expect, it } from 'vitest';
import { caretInPattern, openPattern } from './regex-caret';

// RX-2, P10: where the caret is "in a pattern", for autocomplete and the error line.
describe('the caret and patterns', () => {
	it('finds the opening slash of a pattern still being typed', () => {
		expect(openPattern('/S0[1-9', 7)).toBe(0);
		expect(openPattern('lantern /(720|1080', 18)).toBe(8);
		expect(openPattern('name:/s0', 8)).toBe(5);
		expect(openPattern('-/cam', 5)).toBe(1);
		expect(openPattern('(/x', 3)).toBe(1);
		// An escaped slash doesn't close it.
		expect(openPattern('/AC\\/D', 6)).toBe(0);
	});

	it('finds none where no pattern is open', () => {
		for (const [text, caret] of [
			['/x/ y', 5], // closed before the caret
			['/usr/bin', 8], // its second slash ends the scan
			['tv / mov', 8], // a slash before a space opens nothing
			['a/b', 3], // not at a token start
			['/a"b', 4], // a bare quote makes it words
			['Name:/x', 7], // the field is lower case only
			['lantern', 7]
		] as const)
			expect(openPattern(text, caret), text).toBe(-1);
	});

	it('is in a closed pattern only between its slashes', () => {
		expect(caretInPattern('/abc/ x', 2)).toBe(true);
		expect(caretInPattern('/abc/ x', 5)).toBe(false);
		expect(caretInPattern('/abc/ x', 0)).toBe(false);
	});
});
