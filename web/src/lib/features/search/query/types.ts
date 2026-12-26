import type { Component } from 'svelte';
import type { createSearchState } from '$lib/state/search.svelte';

/** W5's search state (`search`, or a test's `createSearchState(nav)`). */
export type SearchState = ReturnType<typeof createSearchState>;

/** What the bar's lazy part offers the static bar. */
export interface LiveApi {
	/** Sets the query and submits it (the Syntax popover's "Try"). */
	tryQuery(query: string): void;
	focusEnd(): void;
	/** Opens Builder or Natural phrasing under the bar, or closes the one that is open. Nothing opens
	 *  if its chunk doesn't load, or if focus is no longer at `at` (where the press left it) by then. */
	openPanel(which: 'natural' | 'builder', at: Element | null): Promise<void>;
	/** Writes typed text the debounce hasn't yet into the URL (bounded; W5's `flush`). */
	flush(): Promise<void>;
	/** The Syntax popover (its own chunk, loaded on first open); nothing if it doesn't load. */
	loadSyntax(): Promise<SyntaxComponent | undefined>;
}

export type SyntaxComponent = Component<
	{ open?: boolean; ontry: (query: string) => void },
	object,
	'open'
>;
