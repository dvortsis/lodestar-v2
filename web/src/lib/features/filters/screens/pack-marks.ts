// The packs a server-reported pack condition (`GET /filters` `pack_conditions`) reaches, marked
// beside their switch. Kept apart from the notice's wording so the packs list loads only this.

/** A condition naming one rule: `packs.<kind>.<RULE>`. */
const ONE_RULE = /^packs\.(?:downgrade|skipped|narrowed|unknown|override)\.(.+)$/;
/** The conditions that reach every pack rule: the version record lost, or its copies differing. */
const EVERY_RULE = ['packs.lost', 'packs.differ'];

/** The rule a condition reaches, `*` for every rule, or null for none. */
function ruleOf(code: string): string | null {
	if (EVERY_RULE.includes(code)) return '*';
	// A spam signature row belongs to SP-4.
	if (code.startsWith('packs.sp4.row.')) return 'SP-4';
	return ONE_RULE.exec(code)?.[1] ?? null;
}

/** The ids of the packs that hold a rule a condition reaches. */
export function affectedPacks(
	codes: readonly string[] | null | undefined,
	packs: readonly { id: string; rules: readonly { id: string }[] }[]
): Set<string> {
	const rules = new Set((codes ?? []).map(ruleOf));
	return new Set(
		packs.filter((p) => rules.has('*') || p.rules.some((r) => rules.has(r.id))).map((p) => p.id)
	);
}
