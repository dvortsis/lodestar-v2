/**
 * Type to find, for VirtualList's `find`: characters typed within 700 ms of each other make one
 * needle, matched against the start of each row's `text`; the same one again goes to the next match.
 */
export function typeahead<T>(text: (item: T) => string) {
	let typed = '';
	let typedAt = 0;
	return (char: string, items: T[], active: number): number | undefined => {
		const now = Date.now();
		typed = now - typedAt > 700 ? char : typed + char;
		typedAt = now;
		const needle = typed.toLowerCase();
		const same = typed.length > 1 && [...typed].every((c) => c === typed[0]);
		const from = same ? active + 1 : active + (typed.length > 1 ? 0 : 1);
		const n = items.length;
		for (let step = 0; step < n; step++) {
			const i = (from + step) % n;
			if (
				text(items[i] as T)
					.toLowerCase()
					.startsWith(same ? needle[0]! : needle)
			)
				return i;
		}
		return undefined;
	};
}
