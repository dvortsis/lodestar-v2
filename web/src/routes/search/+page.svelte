<script lang="ts">
	// The search page shell (§10.4). Regions, each filled by its own slice:
	//   QueryBar (S-search-1): the search landmark, the query bar and the active-filter strip;
	//   #search-rail (S-search-2): the facet rail;
	//   #results (S-search-3's toolbar, then S-search-2's list);
	//   #search-drawer (S-detail): the detail drawer, a lazy import below.
	// Regions stay empty, with no landmark role, until their slice fills them.
	import { onMount, type Component } from 'svelte';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import QueryBar from '$lib/features/search/query/QueryBar.svelte';
	import { registerSearchCommands } from '$lib/features/search/query/commands';
	import { onFirstInteraction } from '$lib/features/search/query/engaged';

	let bar = $state<ReturnType<typeof QueryBar>>();

	// `/` and the page's scope. `$lib/keys` arrives with the shell's first interaction; this page's
	// listener is added first, so the command exists when the shell replays that first key. With no
	// interaction, the shell attaches its keys after 30 s: register at the same moment, so the first
	// `/` after that finds the command too. A fresh instance, a signed-out visitor or a pending
	// Legal Notice never gets here on a first load: the root layout's boot check sends them to
	// setup or sign-in first (X-setup-token-boot, which replaced X-first-run-search-gate's check).
	const KEYS_AFTER_MS = 30_000;
	onMount(() => {
		let off: (() => void) | undefined;
		let gone = false;
		const stop = onFirstInteraction(() => {
			void import('$lib/keys').then(
				({ keys }) => {
					if (!gone) off = registerSearchCommands(keys, () => bar?.focusEnd());
				},
				() => {}
			); // Shortcuts only: search works without them.
		}, KEYS_AFTER_MS);
		return () => {
			gone = true;
			stop();
			off?.();
		};
	});

	// S-search-2's results: lazy, never on the bare first load. A query (or `hidden`) in the URL needs
	// them at once; otherwise the empty state comes with the first interaction, or after 30 s, as the
	// shell's chrome does (§10.1: the bare page is Lighthouse's). Their sheets come with them.
	// The facet rail's host comes with them; it loads the rail itself where the rail shows. So does
	// S-search-3's toolbar, which shows once there is a query.
	type Panel = typeof import('$lib/features/search/results/ResultsPanel.svelte').default;
	type Host = typeof import('$lib/features/search/facets/FacetsHost.svelte').default;
	type HomeComponent = typeof import('$lib/features/search/home/Home.svelte').default;
	type Bar = typeof import('$lib/features/search/toolbar/ResultsToolbar.svelte').default;
	let Results = $state<Panel>();
	let Toolbar = $state<Bar>();
	let Facets = $state<Host>();
	let Home = $state<HomeComponent>();
	// A failed set shows an alert in #results. It clears the cached promise, so a new query calls
	// `import()` again (Chromium 157 refetches; 153 keeps the failure for the module graph). Retry
	// reloads the page at the current URL, as Insights does. The tab's `window.name` carries a
	// one-shot marker across the reload, never into the URL; it is read and cleared here, and the
	// load it starts at mount sends focus to the results, if nothing else has focus. No later load
	// (the 30 s timer, a browse-mode key) can use it: one that works after a failure sends focus
	// there only if something had it and lost it. The alert node stays while a retry fails
	// again, so it is announced once. Retry writes the bar's typed text into the URL first.
	let retried: boolean | undefined = window.name == 'retry';
	if (retried) window.name = '';
	let loadingResults: Promise<unknown> | undefined;
	let failed = $state<boolean>();
	function loadResults() {
		loadingResults ??= Promise.all([
			import('$lib/features/search/results/ResultsPanel.svelte'),
			import('$lib/features/search/facets/FacetsHost.svelte'),
			import('$lib/features/search/results/row.css'),
			import('$lib/features/search/results/results.css'),
			import('$lib/kit/search/sheets'),
			import('$lib/features/search/toolbar/ResultsToolbar.svelte'),
			import('$lib/features/search/toolbar/toolbar.css'),
			import('$lib/features/search/home/Home.svelte')
		]).then(
			([panel, host, , , , bar, , home]) => {
				// A focused Retry goes away with the alert: focus then moves to the results.
				retried ||= failed && document.activeElement != document.body;
				Home = home.default;
				Results = panel.default;
				Facets = host.default;
				Toolbar = bar.default;
				// Only while nothing has focus: a slow load never pulls it from typing (QueryBar's rule).
				if (retried) setTimeout(() => document.activeElement == document.body && focusResults());
			},
			() => {
				loadingResults = retried = undefined;
				failed = true;
			}
		);
	}
	async function reload() {
		await bar?.flush();
		// Left Search while the flush waited (up to 1 s): no reload, and no marker to leak.
		if (location.pathname == '/search') {
			window.name = 'retry';
			location.reload();
		}
	}
	$effect(() => {
		// QueryBar's own test, written the same way so the two compress together.
		const p = page.url.searchParams;
		const hidden = p.get('hidden');
		if (p.get('q') || p.get('browse') === '1' || hidden === '1' || hidden === 'true') loadResults();
	});
	onMount(() => {
		if (retried) loadResults();
		return onFirstInteraction(loadResults, KEYS_AFTER_MS);
	});

	// "Skip to results" (WCAG 2.4.1): at x-large the facet rail comes before the results, a tab stop
	// per value. The link is the first focusable in the page content (after the shell's skip link and
	// navigation) and goes to the list's active row, or to the region itself while there is no list
	// (the empty state, a skeleton, an error). The list is a grid, or a tree grid while versions
	// are grouped (GS-5).
	function focusResults() {
		const region = document.getElementById('results');
		if (!region) return;
		const row = region.querySelector<HTMLElement>('[role$=grid] [role=row][tabindex="0"]');
		if (row) return row.focus();
		region.tabIndex = -1;
		region.focus();
	}

	// S-detail's drawer: opened with a shallow pushState carrying `detail` in page.state. It loads
	// on first open, so it never joins this route's first load. (A glob stood here until
	// `DetailHost.svelte` existed, so neither slice edited the other's files.)
	// A failed chunk shows an alert at the top of the results (sticky), without taking focus (the
	// row keeps it). Retry reloads at the drawer's URL, which opens the full page (a reload drops
	// page.state). Back clears it, as it closes the drawer; there is no Close (45 kB cap).
	const drawerOpen = $derived('detail' in page.state);
	let Host = $state<Component<{ onfail: () => void }>>();
	let hostFailed = $state<boolean>();
	$effect(() => {
		if (drawerOpen && !Host) {
			hostFailed = false; // a refetch in flight never shows an earlier failure
			import('$lib/features/detail/DetailHost.svelte').then(
				(mod) => (Host = mod.default),
				() => (hostFailed = true)
			);
		}
	});

	// As `pageTitle` (shell/page-title.svelte.ts), here: as a chunk of its own it would cost the first view 116 B.
	$effect(() => {
		document.title = `${m.search_page_title()} · Lodestar`;
	});
</script>

<!-- One wrapper for the pinned bars' measures (results/commands.ts); it draws no box, so the page bar
     sticks to the whole page. -->
<div class="look-page" data-page-frame="">
	<!-- The shell's skip link's classes: visible on focus, and no new utilities in the global sheet. -->
	<a
		href="#results"
		class="sr-only rounded-field bg-primary px-4 py-2 text-primary-content focus:not-sr-only focus:fixed focus:start-2 focus:top-2 focus:z-50 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary focus-visible:outline-solid"
		data-testid="skip-to-results"
		onclick={(e) => (e.preventDefault(), focusResults())}>{m.search_page_skip_results()}</a
	>
	<div class="page-bar" data-fixed="">
		<header class="page-header">
			<div class="page-heading">
				<h1 tabindex="-1">{m.search_page_title()}</h1>
				<p>{m.look_search_lead()}</p>
			</div>
			<!-- The toolbar's views and actions (ResultsToolbar). -->
			<div class="page-tools" id="tools-slot"></div>
		</header>
		<div class="page-toolbar">
			<QueryBar bind:this={bar} quiet={failed && !Results} />
		</div>
	</div>
	<div class="search-grid">
		<!-- S-search-2: the types and the Filters button place themselves in the page bar. -->
		{#if Facets}<Facets />{/if}
		<!-- S-search-3: the results toolbar; S-search-2: the results list. -->
		<div id="results">
			{#if drawerOpen && hostFailed}
				<div class="connection-notice" role="alert">
					<p>{m.search_page_detail_failed()}</p>
					<button class="primary-btn" onclick={() => location.reload()}
						>{m.search_page_retry()}</button
					>
				</div>
			{/if}
			{#if Toolbar}<Toolbar />{/if}
			{#if Results}<Results focusBar={() => bar?.focusEnd()} {Home} />{:else if failed}
				<div class="browse-state" role="alert">
					<p>{m.search_page_results_failed()}</p>
					<button class="primary-btn" onclick={reload}>{m.search_page_retry()}</button>
				</div>
			{/if}
		</div>
		<!-- S-detail: DetailHost puts the details panel beside the page or over it. -->
		{#if Host && !hostFailed}<Host onfail={() => (hostFailed = true)} />{/if}
	</div>
</div>
