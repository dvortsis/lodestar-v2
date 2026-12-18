// The pack conditions the server reports, read for the Filters & Safety notice.
import { describe, expect, it } from 'vitest';
import { conditionLines } from './pack-conditions';
import { affectedPacks } from './pack-marks';

describe('conditionLines', () => {
	it('is empty when nothing is reported', () => {
		expect(conditionLines([], null)).toEqual([]);
		expect(conditionLines(undefined, undefined)).toEqual([]);
	});
	it('reads every known code, in the server order', () => {
		expect(
			conditionLines(
				[
					'packs.lost',
					'packs.row',
					'packs.differ',
					'packs.marker',
					'packs.downgrade.MW-2',
					'packs.skipped.MW-3',
					'packs.narrowed.SP-1',
					'packs.unknown.MW-1',
					'packs.override.SP-2',
					'packs.sp4.row.3',
					'packs.sp4.row.numbers',
					'packs.shadow-in-doubt',
					'packs.review-unreadable'
				],
				null
			)
		).toEqual([
			{ kind: 'lost' },
			{ kind: 'row' },
			{ kind: 'differ' },
			{ kind: 'marker' },
			{ kind: 'downgrade', rule: 'MW-2' },
			{ kind: 'skipped', rule: 'MW-3' },
			{ kind: 'narrowed', rule: 'SP-1' },
			{ kind: 'unknown', rule: 'MW-1' },
			{ kind: 'override', rule: 'SP-2' },
			{ kind: 'sp4_row', row: '3' },
			{ kind: 'sp4_numbers' },
			{ kind: 'shadow' },
			{ kind: 'review' }
		]);
	});
	it('words both marker codes once', () => {
		expect(conditionLines(['packs.marker', 'packs.marker-unreadable'], null)).toEqual([
			{ kind: 'marker' }
		]);
	});
	it('keeps an unknown or incomplete code as it came', () => {
		expect(
			conditionLines(
				['packs.new-thing', 'packs.skipped.', 'packs.sp4.row.', 'packs.sp4.row.key-x'],
				null
			)
		).toEqual([
			{ kind: 'other', code: 'packs.new-thing' },
			{ kind: 'other', code: 'packs.skipped.' },
			{ kind: 'other', code: 'packs.sp4.row.' },
			{ kind: 'other', code: 'packs.sp4.row.key-x' }
		]);
	});
	it('adds the seeding report last', () => {
		expect(conditionLines(['packs.row'], 1_700_000_000)).toEqual([
			{ kind: 'row' },
			{ kind: 'seeded', at: 1_700_000_000 }
		]);
		expect(conditionLines([], 0)).toEqual([{ kind: 'seeded', at: 0 }]);
	});
});

describe('affectedPacks', () => {
	const packs = [
		{ id: 'malware', rules: [{ id: 'MW-1' }, { id: 'MW-2' }] },
		{ id: 'spam', rules: [{ id: 'SP-1' }, { id: 'SP-4' }] },
		{ id: 'fakes', rules: [{ id: 'FK-1' }] }
	];
	const ids = (codes: string[]) => [...affectedPacks(codes, packs)].sort();
	it('marks the pack of each rule a condition names', () => {
		expect(ids(['packs.skipped.MW-2'])).toEqual(['malware']);
		expect(ids(['packs.override.SP-1', 'packs.unknown.MW-1'])).toEqual(['malware', 'spam']);
		expect(ids(['packs.sp4.row.7'])).toEqual(['spam']);
		expect(ids(['packs.sp4.row.numbers'])).toEqual(['spam']);
		expect(ids(['packs.skipped.'])).toEqual([]);
	});
	it('marks every pack for a record lost or in disagreement', () => {
		expect(ids(['packs.lost'])).toEqual(['fakes', 'malware', 'spam']);
		expect(ids(['packs.differ'])).toEqual(['fakes', 'malware', 'spam']);
	});
	it('marks none for conditions that reach no rule', () => {
		expect(
			ids([
				'packs.row',
				'packs.marker',
				'packs.shadow-in-doubt',
				'packs.review-unreadable',
				'packs.new-thing'
			])
		).toEqual([]);
		expect(ids([])).toEqual([]);
	});
});
