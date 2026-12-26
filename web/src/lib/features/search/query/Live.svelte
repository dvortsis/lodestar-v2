<script lang="ts">
	// The query bar's lazy part (QueryBar loads it on the first interaction or a `q` in the URL):
	// the editor, the search state, the parse-error line, the "couldn't check" banner and the
	// active-filter strip (itself lazy until there is a chip). The URL is the state (§10.3): every
	// write goes through W5, after `ensureSearchPath()`.
	import { onDestroy, onMount, untrack } from 'svelte';
	import IconError from '~icons/ph/warning-circle-bold';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import { search, type Ast } from '$lib/state/search.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Chip from '$lib/ui/labels/Chip.svelte';
	import { chipClauses, rootWithout, topLevel, withoutFilters, type Clause } from './clauses';
	import { attach, type Editor } from './editor';
	import { ensureSearchPath } from './path';
	import { errorRange } from './spans';
	import { openPattern } from './regex-caret';
	import { isUnfinished } from './unfinished';
	import type { SearchState, SyntaxComponent } from './types';

	interface Props {
		el: HTMLElement;
		searchState?: SearchState;
		/** No suggestions (QueryBar). */
		quiet?: boolean;
		/** The message line's id (the editor's aria-describedby). */
		message: string;
		onescape: () => boolean;
		/** The bar's text, each time it changes. */
		ontext: (text: string) => void;
		/** True once if Enter was pressed before this part loaded. */
		takeSubmit: () => boolean;
		/** An IME composition is open right now (the static bar tracks it from first paint). */
		composing: () => boolean;
		/** The panel open under the bar (its buttons are the static bar's). */
		panel: 'natural' | 'builder' | null;
	}
	let {
		el,
		searchState,
		quiet,
		message,
		onescape,
		ontext,
		takeSubmit,
		composing,
		panel = $bindable()
	}: Props = $props();
	const s = $derived(searchState ?? search);

	let editor: Editor | undefined;
	/** The caret while the suggestions are open (Assist reports it), else null. */
	let suggestCaret = $state<number | null>(null);

	function setText(text: string) {
		ensureSearchPath();
		s.setText(text);
	}

	/** The text Enter last searched; Assist, mounting later, must not treat it as fresh typing. */
	let submittedText: string | null = null;
	function submit() {
		suggestCaret = null; // Enter shows an error at once
		failed = false; // a part that couldn't load has nothing to do with this search
		submittedText = editor?.text ?? s.text;
		ensureSearchPath();
		void s.submit().then(() => {
			if (!s.parseError && s.text.trim()) recordRecent?.(s.text);
		});
	}

	// Autocomplete, natural phrasing and the Builder (S-search-4) are their own chunks, loaded on
	// the first focus or keystroke, or the toggle: never part of the page's first load.
	let Assist = $state<typeof import('../assist/Assist.svelte').default>();
	let Natural = $state<typeof import('../assist/Natural.svelte').default>();
	let Builder = $state<typeof import('../assist/Builder.svelte').default>();
	let recordRecent: ((q: string) => void) | undefined;
	let assisting: Promise<unknown> | undefined;
	function loadAssist() {
		assisting ??= Promise.all([
			import('../assist/Assist.svelte'),
			import('../assist/recent'),
			import('../assist/assist.css')
		]).then(([a, r]) => {
			recordRecent = r.addRecent;
			Assist = a.default;
		});
		assisting.catch(() => {
			assisting = undefined;
			awaitUser(); // the next key or focus tries again
		});
		return assisting;
	}

	/** An accepted suggestion, an applied preview: the text goes in as typed text would. */
	function acceptText(text: string, run: boolean) {
		editor?.set(text);
		setText(text);
		editor?.focusEnd();
		if (run) submit();
	}

	/** The Syntax popover, Builder or Natural phrasing couldn't load (as QueryBar's own `failed`). */
	let failed = $state(false);

	/** Counts the presses: the last one wins, whichever part loads first. */
	let presses = 0;

	export async function openPanel(which: 'natural' | 'builder', at: Element | null) {
		const press = ++presses;
		if (panel === which) return closePanel();
		failed = false;
		try {
			const loaded =
				which === 'natural'
					? (await import('../assist/Natural.svelte')).default
					: (await import('../assist/Builder.svelte')).default;
			await loadAssist();
			// Focus went elsewhere, to typing say: a slow load mustn't pull it back.
			if (press !== presses || document.activeElement !== at) return;
			if (which === 'natural') Natural = loaded as typeof Natural;
			else Builder = loaded as typeof Builder;
			panel = which;
		} catch {
			failed = true; // the button stays, and a press tries again
		}
	}
	function closePanel() {
		panel = null;
		editor?.focusEnd();
	}

	// The URL is the state: adopt outside changes (back/forward, a pasted link, a facet click).
	// An empty query in an empty bar has nothing to adopt or parse: no request for the bare page.
	$effect(() => {
		const q = page.url.searchParams.get('q');
		untrack(() => {
			if (q || s.text) s.sync();
		});
	});

	// The state's text (the URL's query, the canonical text after Enter or a chip) shows in the bar.
	$effect(() => {
		const text = s.text;
		untrack(() => {
			if (editor && text !== editor.text) editor.set(text);
		});
	});

	onMount(() => {
		import('./bar.css').catch(() => {}); // the bar works without it
		const midComposition = composing();
		editor = attach(el, {
			onchange: setText,
			onsubmit: submit,
			onescape,
			onrender: ontext,
			composing: midComposition
		});
		// Whatever was typed before this loaded. After the URL sync above (effects run in order), so
		// the URL's empty query does not wipe it. Mid-composition, compositionend reports it instead.
		if (!midComposition) {
			if (editor.text && editor.text !== s.text) setText(editor.text);
			else if (s.text) editor.set(s.text, true); // the URL's query, adopted before the editor existed
		}
		if (takeSubmit()) submit();
		// Autocomplete loads when the user starts: already in the bar, else at the first focus or key.
		// A pasted link alone loads nothing of it, and shows none of its row (no layout shift).
		if (document.activeElement === el) void loadAssist();
		else awaitUser();
	});
	const startAssist = () => void loadAssist();
	function awaitUser() {
		el.addEventListener('focus', startAssist, { once: true });
		el.addEventListener('input', startAssist, { once: true });
	}
	onDestroy(() => {
		el.removeEventListener('focus', startAssist);
		el.removeEventListener('input', startAssist);
		editor?.destroy();
		s.cancelPending();
	});

	const blank = $derived(!s.text.trim());
	/** Still the text that was parsed: on an error W5 keeps the raw text in the URL. */
	const settled = $derived(!s.parsing && s.text === s.q);
	const syntaxAny = $derived(
		!blank && settled && s.parseError?.code === 'query_syntax' ? s.parseError : null
	);
	// A token still being typed, with its suggestions open, is not an error yet; nor is anything in a
	// pattern still being typed (RX-2, P10). Enter shows it (it clears `suggestCaret`).
	const syntax = $derived.by(() => {
		if (!syntaxAny) return null;
		const range = errorRange(s.text, syntaxAny.start, syntaxAny.end);
		const open = suggestCaret === null ? -1 : openPattern(s.text, suggestCaret);
		return isUnfinished(range, suggestCaret) || (open >= 0 && range.from >= open)
			? null
			: syntaxAny;
	});
	// Any other failure (network, 5xx) is a banner; a 401 is the shell's (it goes to sign-in).
	const unchecked = $derived(
		!blank &&
			!s.parsing &&
			!!s.parseError &&
			s.parseError.code !== 'query_syntax' &&
			s.parseError.code !== 'login_required'
	);

	$effect(() => {
		const range = syntax ? errorRange(s.text, syntax.start, syntax.end) : null;
		untrack(() => editor?.setError(range));
		if (syntax) el.setAttribute('aria-invalid', 'true');
		else el.removeAttribute('aria-invalid');
	});

	// The strip explains the results, which still show the last query that parsed: keep its AST
	// while an error is showing (W5 clears `ast` on an error).
	let shown = $state.raw<Ast | null>(null);
	$effect(() => {
		const ast = s.ast;
		if (ast) shown = ast;
		else if (!s.parseError && !s.parsing) shown = null;
	});
	const clauses = $derived(chipClauses(shown));
	const hidden = $derived(s.hidden);

	let Strip = $state<typeof import('./FilterStrip.svelte').default>();
	let stripFailed = $state(false);
	$effect(() => {
		if ((clauses.length || hidden) && !Strip)
			void import('./FilterStrip.svelte').then(
				(mod) => (Strip = mod.default),
				() => (stripFailed = true)
			);
	});

	// Polite announcements ("Removed filter: …"). Cleared first so a repeat is read again.
	let said = $state('');
	function announce(text: string) {
		said = '';
		requestAnimationFrame(() => (said = text));
	}

	/** A removal in flight: the next one builds on it, so quick removals in a row all land. */
	let pending: { ast: Ast; labels: string[] } | null = null;

	const removed = (labels: string[]) =>
		labels.map((label) => m.search_filters_removed({ label })).join(' ');

	async function remove(clause: Clause) {
		const base = pending?.ast ?? shown;
		if (!base) return;
		// By identity: the clause may have moved (an earlier removal) or gone (a new query).
		const index = topLevel(base).indexOf(clause.node);
		if (index < 0) return;
		const sent = rootWithout(base, index);
		const labels = [...(pending?.labels ?? []), clause.label.text];
		pending = { ast: sent, labels };
		ensureSearchPath();
		try {
			await s.setAst(sent);
		} finally {
			if (pending?.ast === sent) pending = null;
		}
		// Superseded by a newer removal, which carries this label and announces it.
		if (s.ast === sent) announce(removed(labels));
	}

	async function removeHidden(label: string) {
		ensureSearchPath();
		await s.setHidden(false);
		announce(m.search_filters_removed({ label }));
	}

	async function clearAll() {
		ensureSearchPath();
		if (s.browse) {
			await s.reset();
			announce(m.search_filters_cleared());
			return;
		}
		const base = pending?.ast ?? shown;
		if (base && clauses.length) {
			// One history entry for both: the filters and `hidden`.
			const sent = withoutFilters(base);
			pending = { ast: sent, labels: [] };
			try {
				await s.setAst(sent, s.hidden ? { hidden: false } : {});
			} finally {
				if (pending?.ast === sent) pending = null;
			}
			if (s.ast !== sent) return; // superseded
		} else if (s.hidden) {
			await s.setHidden(false);
		}
		announce(m.search_filters_cleared());
	}

	export function tryQuery(query: string) {
		setText(query);
		submit();
		editor?.focusEnd();
	}

	export function focusEnd() {
		editor?.focusEnd();
	}

	export function flush() {
		return s.flush();
	}

	export async function loadSyntax(): Promise<SyntaxComponent | undefined> {
		failed = false;
		try {
			return (await import('./SyntaxPopover.svelte')).default;
		} catch {
			failed = true;
		}
	}
</script>

<!-- Beside Builder and Natural phrasing, and on a line of its own below `large` (bar.css). An error's
     text wraps rather than being cut, so its "what to do" part stays readable at 320 px (WCAG 1.4.10). -->
<p
	id={message}
	data-live
	role="status"
	class="min-w-0 flex-1 text-small"
	class:text-error={!!syntax || failed}
>
	{#if syntax}
		<IconError class="qt-icon inline size-4" aria-hidden="true" />
		{m.search_query_error_lead()}
		{syntax.message}
	{:else if failed || (stripFailed && !Strip && (clauses.length || hidden))}
		{m.search_query_part_failed()}
	{/if}
</p>
{#if unchecked}
	<Banner kind="error" title={m.search_query_check_failed()} class="w-full">
		{m.search_query_check_failed_body()}
		{#snippet action()}
			<Button dense onclick={submit}>{m.search_query_retry()}</Button>
		{/snippet}
	</Banner>
{/if}
{#if Strip && (clauses.length || hidden)}
	<Strip
		{clauses}
		{hidden}
		{el}
		onremove={remove}
		onremovehidden={removeHidden}
		onclear={clearAll}
	/>
{:else if clauses.length || hidden}
	<!-- The strip's first line, held while its chunk loads (a pasted link with filters): the results
	     below don't move when it arrives (§10.1, no layout shift). An unseen, inert chip and "Clear
	     all", so the height is the strip's own, a coarse pointer's 44 px targets included. -->
	<div
		class="flex w-full flex-wrap items-center gap-2 opacity-0"
		aria-hidden="true"
		inert
		data-testid="filter-strip-reserve"
	>
		<Chip onremove={() => {}} removeLabel=""><span>&nbsp;</span></Chip>
		<Button variant="quiet" dense>{m.search_filters_clear_all()}</Button>
	</div>
{/if}
{#if panel === 'natural' && Natural}
	<Natural
		text={s.text}
		dismiss={closePanel}
		{announce}
		apply={(canonical) => {
			acceptText(canonical, true);
			panel = null;
			announce(m.search_assist_natural_applied());
		}}
	/>
{:else if panel === 'builder' && Builder}
	<Builder
		ast={shown}
		close={closePanel}
		{announce}
		apply={async (next) => {
			ensureSearchPath();
			await s.setAst(next);
		}}
	/>
{/if}
{#if Assist}
	<Assist
		{el}
		{quiet}
		text={() => editor?.text ?? ''}
		accept={acceptText}
		{announce}
		hidden={() => s.hidden}
		onsuggest={(caret) => (suggestCaret = caret)}
		submitted={() => submittedText !== null && submittedText === (editor?.text ?? '')}
	/>
{/if}
<p class="sr-only" aria-live="polite">{said}</p>
