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
		const again = typed === char.repeat(typed.length); // the first character counts too
		const needle = (again ? char : typed).toLowerCase();
		const from = again ? active + 1 : active;
		const n = items.length;
		for (let step = 0; step < n; step++) {
			const i = (from + step) % n;
			if (
				text(items[i] as T)
					.toLowerCase()
					.startsWith(needle)
			)
				return i;
		}
		return undefined;
	};
}
