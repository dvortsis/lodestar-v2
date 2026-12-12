// Reactive stand-ins for FacetsHost's spec: W5's query (`ast`, `text`, `q`) and the results' shown
// query and lease, so the host's effects follow them as they do in the app.
import type { Ast } from '$lib/state/search.svelte';

let ast = $state.raw<Ast | null>(null);
let text = $state('');
let shown = $state<string | null>(null);
let lease = $state<string | null>(null);

export const hostSearch = {
	get ast() {
		return ast;
	},
	get text() {
		return text;
	},
	get q() {
		return text;
	},
	setAst: async (next: Ast) => {
		ast = next;
	}
};

export const hostResults = {
	get shown() {
		return shown;
	},
	get lease() {
		return lease;
	}
};

/** W5 parsed `next` (a submit, or a resubmit of the same text: a new AST each time). */
export function parsed(next: Ast | null, t = '') {
	ast = next;
	text = t;
}

/** The results answered `q`: the key the results store keeps for it, and its lease. */
export function answered(q: Ast | null, l: string | null = 'L1') {
	shown = q === null ? null : JSON.stringify([q, 'relevance', false, false, false]);
	lease = l;
}
