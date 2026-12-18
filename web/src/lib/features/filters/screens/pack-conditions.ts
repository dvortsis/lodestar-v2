// The server's pack conditions (`GET /filters` `pack_conditions` and `packs_seeded_over_rules`),
// read for the Filters & Safety notice: one line per condition, worded from its code. The server
// decides every condition; this only words it. `pack-marks.ts` reads which packs they reach.

/** One condition, as the notice words it. */
export type ConditionLine =
	| { kind: 'lost' | 'row' | 'differ' | 'marker' | 'shadow' | 'review' | 'sp4_numbers' }
	| { kind: 'downgrade' | 'skipped' | 'narrowed' | 'unknown' | 'override'; rule: string }
	| { kind: 'sp4_row'; row: string }
	| { kind: 'seeded'; at: number }
	| { kind: 'other'; code: string };

/** The `packs.<kind>.<RULE>` conditions that name one rule. */
const PER_RULE = ['downgrade', 'skipped', 'narrowed', 'unknown', 'override'] as const;
const SP4_ROW = 'packs.sp4.row.';

const plain: Record<string, ConditionLine['kind']> = {
	'packs.lost': 'lost',
	'packs.row': 'row',
	'packs.differ': 'differ',
	'packs.marker': 'marker',
	'packs.marker-unreadable': 'marker',
	'packs.shadow-in-doubt': 'shadow',
	'packs.review-unreadable': 'review',
	'packs.sp4.row.numbers': 'sp4_numbers'
};

function line(code: string): ConditionLine {
	const kind = plain[code];
	if (kind) return { kind } as ConditionLine;
	// A row that doesn't read is named by its number; any other key is shown as it came.
	if (code.startsWith(SP4_ROW) && /^\d+$/.test(code.slice(SP4_ROW.length))) {
		return { kind: 'sp4_row', row: code.slice(SP4_ROW.length) };
	}
	for (const k of PER_RULE) {
		const prefix = `packs.${k}.`;
		if (code.startsWith(prefix) && code.length > prefix.length) {
			return { kind: k, rule: code.slice(prefix.length) };
		}
	}
	return { kind: 'other', code };
}

const sameLine = (a: ConditionLine, b: ConditionLine) => JSON.stringify(a) === JSON.stringify(b);

/** The notice's lines, in the server's order, each once; empty when there's nothing to report. */
export function conditionLines(
	codes: readonly string[] | null | undefined,
	seededAt: number | null | undefined
): ConditionLine[] {
	const out: ConditionLine[] = [];
	for (const code of codes ?? []) {
		const l = line(code);
		if (!out.some((o) => sameLine(o, l))) out.push(l);
	}
	if (seededAt != null) out.push({ kind: 'seeded', at: seededAt });
	return out;
}
