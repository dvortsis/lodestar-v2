import { describe, expect, it } from 'vitest';
import { regexEnd } from './regex';
import { tokenize } from './tokenize';

/** [kind, text] pairs, for readable expectations. */
const parts = (text: string) => tokenize(text).map((t) => [t.kind, text.slice(t.from, t.to)]);
const patterns = (text: string) =>
	tokenize(text)
		.filter((t) => t.kind === 'regex')
		.map((t) => text.slice(t.from, t.to));

/**
 * The Rust lexer's `regex_literal` (crates/search/src/query.rs), transcribed over code points as
 * it is written there: the reference the property below holds `regexEnd` to. Returns the end as a
 * UTF-16 offset, or -1 for plain words.
 */
function reference(q: string, open: number): number {
	const space = (c: string) => c === ' ' || c === '\t' || c === '\n' || c === '\r' || c === '\f';
	const endsWord = (c: string | undefined) =>
		c === undefined || space(c) || c === '(' || c === ')' || c === '"' || c === '|';
	const first = q[open + 1];
	if (first === undefined || space(first) || first === ')') return -1;
	const chars = [...q.slice(open + 1)];
	let at = open + 1;
	for (let k = 0; k < chars.length; k++) {
		const c = chars[k]!;
		if (c === '/') return endsWord(q[at + 1]) ? at + 1 : -1;
		if (c === '"') return -1;
		if (c === '\\' && k + 1 < chars.length) {
			at += c.length;
			k++;
			at += chars[k]!.length;
			continue;
		}
		at += c.length;
	}
	return -1;
}

/** Small deterministic PRNG (mulberry32), so the property runs are reproducible. */
function rng(seed: number) {
	return () => {
		seed |= 0;
		seed = (seed + 0x6d2b79f5) | 0;
		let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
		t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
		return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
	};
}

describe('regex in the query bar (RX-2)', () => {
	it('marks the guide’s patterns', () => {
		// docs/query-language.md "Regular expressions".
		expect(patterns('/S0[1-9]E\\d+/')).toEqual(['/S0[1-9]E\\d+/']);
		expect(parts('name:/(720|1080)p/')).toEqual([
			['field', 'name:'],
			['regex', '/(720|1080)p/']
		]);
		expect(parts('show /s\\d\\de\\d\\d/')).toEqual([
			['text', 'show '],
			['regex', '/s\\d\\de\\d\\d/']
		]);
		expect(parts('-/\\bcam\\b/')).toEqual([
			['operator', '-'],
			['regex', '/\\bcam\\b/']
		]);
		expect(patterns('/AC\\/DC/')).toEqual(['/AC\\/DC/']);
		expect(patterns('/\\"live\\"/')).toEqual(['/\\"live\\"/']);
	});

	it('leaves slashes that delimit nothing as words', () => {
		// The guide's plain-word cases, and the Rust lexer's tests.
		for (const q of [
			'tv / movies / 1080p',
			'/usr/bin',
			'/usr',
			'movies /2023',
			'/',
			'a/b/',
			'(x /)'
		])
			expect(patterns(q), q).toEqual([]);
		// A closing `/` not followed by what ends a word: `/or/x` is a word.
		expect(patterns('/or/x')).toEqual([]);
		// A bare quote before the closing `/` makes it words.
		expect(patterns('/a"b/')).toEqual([]);
		// `Name:` isn't the field (lower case only), so its slashes stay a word.
		expect(patterns('Name:/x/')).toEqual([]);
	});

	it('ends a pattern where a word could end', () => {
		expect(patterns('/x/ y')).toEqual(['/x/']);
		expect(patterns('(/x/)')).toEqual(['/x/']);
		expect(patterns('/x/|/y/')).toEqual(['/x/', '/y/']);
		expect(patterns('/x/"y"')).toEqual(['/x/']);
		expect(patterns('/or/(x)')).toEqual(['/or/']);
		// An empty pattern still delimits: the server reports it at this span.
		expect(patterns('// x')).toEqual(['//']);
		// An escape at the end never closes it.
		expect(regexEnd('/a\\', 0)).toBe(-1);
		expect(regexEnd('/a\\/', 0)).toBe(-1);
	});

	it('agrees with the Rust lexer’s own cases', () => {
		// crates/search/src/query.rs tests: plain words.
		for (const q of [
			'/a/b',
			'x / y/',
			'/a/b/c',
			'x /abc',
			'name:/usr/bin',
			'name:/usr',
			'/a\\/',
			'(x /) y/',
			'/a"b/" c'
		])
			expect(patterns(q), q).toEqual([]);
		// And patterns.
		expect(patterns('x (y | /a b/)')).toEqual(['/a b/']);
		expect(patterns('/say \\"hi\\"/')).toEqual(['/say \\"hi\\"/']);
	});

	it('matches the Rust lexer on random text', () => {
		const alphabet = [
			'/',
			'/',
			'\\',
			'"',
			' ',
			'(',
			')',
			'|',
			'a',
			'é',
			'😀',
			'n',
			'ame:',
			'\t',
			'-'
		];
		const next = rng(0x5eed);
		for (let run = 0; run < 3000; run++) {
			const len = Math.floor(next() * 14);
			let q = '';
			for (let i = 0; i < len; i++) q += alphabet[Math.floor(next() * alphabet.length)];
			for (let i = 0; i < q.length; i++)
				if (q[i] === '/') expect(regexEnd(q, i), JSON.stringify([q, i])).toBe(reference(q, i));
			// The tokens still concatenate back to the input.
			expect(
				tokenize(q)
					.map((t) => q.slice(t.from, t.to))
					.join('')
			).toBe(q);
		}
	});
});
