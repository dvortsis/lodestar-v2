import { describe, expect, it } from 'vitest';
import * as classes from './classes';
import * as reading from './reading';

const all = { ...classes, ...reading };
const { PAGE_BODY, PAGE_BODY_FULL, PAGE_COLUMN, PAGE_FRAME, PAGE_H1 } = all;
const tokens = (s: string) => s.split(/\s+/);

describe('page frame classes', () => {
	it('has the shared gutters, 16 px and 24 px from large', () => {
		expect(tokens(PAGE_FRAME)).toEqual(
			expect.arrayContaining(['px-4', 'large:px-6', 'py-4', 'large:py-6', 'print:p-0'])
		);
	});

	it('has two widths, both centred, and a reading column at the start of its page', () => {
		expect(tokens(PAGE_FRAME)).toEqual(expect.arrayContaining(['mx-auto', 'max-w-shell']));
		expect(tokens(PAGE_BODY)).toEqual(expect.arrayContaining(['mx-auto', 'max-w-page']));
		expect(PAGE_BODY_FULL).not.toMatch(/max-w|mx-auto/);
		expect(tokens(PAGE_COLUMN)).toContain('max-w-(--manuscript-width)');
		expect(tokens(PAGE_COLUMN)).not.toContain('mx-auto');
	});

	it('is the display h1 with the shared focus ring', () => {
		expect(tokens(PAGE_H1)).toEqual(
			expect.arrayContaining(['text-display', 'font-semibold', 'focus-visible:outline-primary'])
		);
	});

	it('uses no hex and no arbitrary values (the spacing steps are checked by the bans script)', () => {
		for (const value of Object.values(all))
			for (const t of tokens(value)) expect(t).not.toMatch(/#|\[/);
	});
});
