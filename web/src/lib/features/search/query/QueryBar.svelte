<script module lang="ts">
	// Safari's `autocorrect`, typed for the bar (Svelte types it on <input> only), so it is a
	// static attribute in the markup instead of code. Type-only: nothing reaches the bundle.
	declare module 'svelte/elements' {
		// eslint-disable-next-line @typescript-eslint/no-unused-vars -- a merge repeats the parameter
		interface HTMLAttributes<T extends EventTarget> {
			autocorrect?: 'on' | 'off' | '' | undefined | null;
		}
	}
</script>

<script lang="ts">
	// The query bar (§10.4) and the search landmark around it. Only this markup is on the bare
	// page's first load (§10.1: the 102,400-byte Lighthouse budget had about 1 KB left): the field
	// takes typing natively until the first interaction, or a `q` in the URL, loads the editor, the
	// search state and the strip (`Live.svelte`), which then pick up whatever was typed.
	// No route stylesheet either (the 20 KB CSS budget had 0.18 KB left): first-paint geometry is
	// built from emitted utilities and token variables; everything else is in Live's stylesheet.
	// The field is a line and its padding high, so it grows with the text; app.html's is the same.
	import { onMount, tick } from 'svelte';
	import { page } from '$app/state';
	import { FOCUS_RING, TARGET_MIN } from '$lib/ui/classes';
	import { m } from '$lib/paraglide/messages.js';
	import { onFirstInteraction } from './engaged';
	import type { LiveApi, SearchState, SyntaxComponent } from './types';

	interface Props {
		/** W5's search state; tests pass `createSearchState(nav)`. Defaults to `search`. */
		searchState?: SearchState;
		/** The results couldn't load: no suggestions, which would lie over their Retry. */
		quiet?: boolean;
	}
	let { searchState, quiet }: Props = $props();

	// svelte-ignore non_reactive_update (bound at mount, before anything reads it)
	let el: HTMLDivElement;
	/** What the bar holds, for the placeholder and Natural phrasing. */
	let text = $state('');
	let Live = $state<typeof import('./Live.svelte').default>();
	// svelte-ignore non_reactive_update (read by calls and by the URL effect, which needn't rerun on it)
	let live: LiveApi | undefined;
	let Syntax = $state<SyntaxComponent>();
	let syntaxOpen = $state(false);
	/** The panel open under the bar; the lazy part sets it. */
	let panel = $state<'natural' | 'builder' | null>(null);
	/** Enter pressed before the editor loaded: submitted once it has. */
	let pendingSubmit = false;
	/** An IME composition is open (tracked from first paint, for an editor that loads mid-way). */
	let composing = false;
	let loading: Promise<unknown> | undefined;

	/** The editor couldn't load. Said, since some browsers never ask for a failed part again (CI's
	 *  Chromium 141, say): there only a reload helps, and until then the bar can't search. */
	let failed = $state(false);

	/** Never rejects: the bar stays as it is, and the next press tries again. */
	function engage() {
		return (loading ??= import('./Live.svelte').then(
			(mod) => (Live = mod.default),
			() => {
				loading = undefined;
				failed = true;
			}
		));
	}

	onMount(() => onFirstInteraction(engage));

	// A query (or `hidden`) in the URL needs its text, checks and chips now: a pasted link, back.
	// `hidden` reads as W5's `readUrl` does ("1" or "true"); importing it would put W5 on the
	// first load.
	// Until the editor loads, the bar holds the URL's query as the editor will show it, so a
	// select-all there selects it and nothing moves when the editor arrives (#1092). The editor takes
	// bar text that differs from the URL's query as typed, so a query with a line break (shown as a
	// space) is left to the editor: `.` matches no line break, and `null` tests as "null".
	$effect(() => {
		const p = page.url.searchParams;
		const q = p.get('q');
		const hidden = p.get('hidden');
		if (q || p.get('browse') === '1' || hidden === '1' || hidden === 'true') void engage();
		// eslint-disable-next-line svelte/no-dom-manipulating -- Svelte renders nothing inside the bar
		if (!live) text = el.textContent = (/^.*$/.test(q as string) && q) || '';
	});

	/** `/` (search.focus): focus with the caret at the end. */
	export const focusEnd = () => {
		if (live) return live.focusEnd();
		void engage();
		el.focus(); // bound at mount, before the page can hold this component
		getSelection()?.collapse(el, el.childNodes.length);
	};

	/** Search's Retry: typed text the URL doesn't hold yet goes in first (none before the editor). */
	export const flush = () => live?.flush();

	/** The lazy part, once mounted. */
	const ready = (): Promise<LiveApi | undefined> =>
		engage()
			.then(tick)
			.then(() => live);

	// Both open only if focus is still where the press left it: a slow load mustn't pull it from typing.
	// Read at the press, as Safari doesn't focus a button that is pressed.
	const openSyntax = async () => {
		const at = document.activeElement;
		const loaded = await (await ready())?.loadSyntax();
		if (!loaded) return; // the chunk didn't load: the bar says so
		const still = document.activeElement === at;
		Syntax = loaded;
		if (still) syntaxOpen = true;
	};

	/** Builder and Natural phrasing are there from the first paint (§10.4): a press loads the rest. */
	const openPanel = async (which: 'natural' | 'builder') => {
		const at = document.activeElement;
		(await ready())?.openPanel(which, at);
	};

	const tryQuery = async (query: string) => (await ready())?.tryQuery(query);

	/** The editor's Esc: an open popover closes first (S-search-4 adds its listbox here). */
	const onescape = () => syntaxOpen && !(syntaxOpen = false); // true when it closed one
</script>

<search
	data-search-bar
	class="flex flex-wrap items-center gap-x-2 gap-y-1 xx-large:max-w-6xl"
	aria-labelledby="search-query-label"
>
	<span id="search-query-label" class="sr-only">{m.search_query_label()}</span>
	<div class="flex w-full items-center gap-2">
		<div class="relative min-w-0 flex-1">
			<!-- The listbox (S-search-4) attaches here: aria-controls, and aria-expanded while open.
			     ARIA 1.2 needs aria-controls only while the popup is shown, which it never is yet. -->
			<!-- svelte-ignore a11y_role_has_required_aria_props -->
			<div
				bind:this={el}
				role="combobox"
				contenteditable="plaintext-only"
				tabindex="0"
				aria-expanded="false"
				aria-autocomplete="list"
				aria-haspopup="listbox"
				aria-labelledby="search-query-label"
				aria-describedby="search-query-message"
				spellcheck="false"
				autocapitalize="off"
				autocorrect="off"
				enterkeyhint="search"
				inputmode="search"
				data-testid="query-editor"
				class="block w-full overflow-x-auto rounded-field border border-field-border bg-base-100 px-4 text-body-lg {FOCUS_RING}"
				style="height:calc(1lh + var(--spacing) * 6);padding-block:calc(var(--spacing) * 3 - var(--border));white-space:pre;overflow-y:hidden;scrollbar-width:none"
				oninput={() => (text = el.textContent!)}
				oncompositionstart={() => (composing = true)}
				oncompositionend={() => (composing = false)}
				onkeydown={(e) => {
					if (e.key === 'Enter' && !Live) {
						e.preventDefault();
						pendingSubmit = true;
						engage(); // again, if it failed before: the bar says when it can't
					}
				}}
			></div>
			<!-- The placeholder: never the accessible name (that is the label). The short one fits a phone. -->
			<span
				aria-hidden="true"
				hidden={!!text}
				class="pointer-events-none absolute inset-0 truncate px-4 py-3 text-body-lg text-muted-text"
				><span class="medium:hidden">{m.search_query_placeholder_short()}</span><span
					class="hidden medium:inline">{m.search_query_placeholder()}</span
				></span
			>
		</div>
		{#if Syntax}
			<Syntax bind:open={syntaxOpen} ontry={tryQuery} />
		{:else}
			<button
				class="btn btn-ghost {FOCUS_RING} {TARGET_MIN}"
				aria-haspopup="dialog"
				onclick={openSyntax}>{m.search_query_syntax()}</button
			>
		{/if}
	</div>
	<!-- `ms-1`: its text starts where the field's does. -->
	<button
		class="ms-1 btn btn-ghost btn-sm {FOCUS_RING} {TARGET_MIN}"
		aria-expanded={panel === 'builder'}
		onclick={() => openPanel('builder')}>{m.search_assist_builder()}</button
	>
	<button
		class="btn btn-ghost btn-sm {FOCUS_RING} {TARGET_MIN}"
		aria-expanded={panel === 'natural'}
		disabled={!text.trim()}
		onclick={() => openPanel('natural')}>{m.search_assist_natural()}</button
	>
	{#if Live}
		<Live
			bind:panel
			bind:this={live}
			{el}
			{searchState}
			{quiet}
			message="search-query-message"
			{onescape}
			ontext={(v: string) => (text = v)}
			composing={() => composing}
			takeSubmit={() => pendingSubmit && !(pendingSubmit = false)}
		/>
	{:else}
		<!-- The message's place: beside the buttons, whose row is always there, so nothing shifts. -->
		<p
			id="search-query-message"
			role="status"
			class={failed ? 'basis-full text-small text-error' : 'min-w-0 flex-1 text-small'}
		>
			{failed ? m.search_query_part_failed() : ''}
		</p>
	{/if}
</search>
