import type { Component } from 'svelte';
import type { createSearchState } from '$lib/state/search.svelte';

/** W5's search state (`search`, or a test's `createSearchState(nav)`). */
export type SearchState = ReturnType<typeof createSearchState>;

/** What the bar's lazy part offers the static bar. */
export interface LiveApi {
	/** Sets the query and submits it (the Syntax popover's "Try"). */
	tryQuery(query: string): void;
	focusEnd(): void;
	/** Opens Builder or Natural phrasing under the bar, or closes the one that is open. Rejects when
	 *  a chunk doesn't load; opens nothing if `still` says the user has left the button by then. */
	openPanel(which: 'natural' | 'builder', still: () => boolean): Promise<void>;
	/** Writes typed text the debounce hasn't yet into the URL (bounded; W5's `flush`). */
	flush(): Promise<void>;
	/** The Syntax popover (its own chunk, loaded on first open). */
	loadSyntax(): Promise<SyntaxComponent>;
}

export type SyntaxComponent = Component<
	{ open?: boolean; ontry: (query: string) => void },
	object,
	'open'
>;
