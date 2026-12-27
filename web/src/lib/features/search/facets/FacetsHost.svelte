<script lang="ts">
	// Where the facet rail lives (§10.15), loaded with the results:
	// - x-large and up: the 264 px rail, in flow (`#search-rail`);
	// - large: a "Filters (N)" button opening a left sheet; a click applies at once;
	// - medium and small: a bottom sheet that stages its clicks. "Show N results" counts the staged
	//   query (`/facets`'s `total`), and nothing is written until it is pressed.
	// The rail's chunk, its counts and the sheet load only where the rail shows: below x-large, on
	// the first open.
	import { createPending } from './pending.svelte';
	import { onMount, untrack } from 'svelte';
	import Icon from '$lib/kit/Icon.svelte';
	import { portal } from '$lib/kit/portal';
	import { formatCompact, formatCount } from '$lib/format';
	import { valueLabel } from '$lib/format/label-release';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { search, type Ast } from '$lib/state/search.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import { loaded, missed, part } from '$lib/ui/part/part';
	import { chipClauses } from '../query/clauses';
	import { ensureSearchPath } from '../query/path';
	import { results } from '../results/results.svelte';
	import { createFacets, MORE } from './facets.svelte';
	import { clearField, fieldOf, selection, toggleValue } from './toggle';

	type Mode = 'rail' | 'left' | 'bottom';
	// design-tokens.md §7: x-large 1024 px, large 640 px.
	const RAIL = '(min-width: 1024px)';
	const LEFT = '(min-width: 640px)';
	const modeNow = (): Mode =>
		typeof matchMedia !== 'function' || matchMedia(RAIL).matches
			? 'rail'
			: matchMedia(LEFT).matches
				? 'left'
				: 'bottom';

	// Read at once, so a narrow first render never builds the rail.
	let mode = $state<Mode>(modeNow());
	onMount(() => {
		if (typeof matchMedia !== 'function') return;
		const rail = matchMedia(RAIL);
		const left = matchMedia(LEFT);
		const update = () => {
			const next = modeNow();
			if (next !== mode) open = false; // a sheet doesn't follow the page across breakpoints
			mode = next;
		};
		rail.addEventListener('change', update);
		left.addEventListener('change', update);
		return () => {
			rail.removeEventListener('change', update);
			left.removeEventListener('change', update);
		};
	});

	const locale = $derived(currentLocale());
	let open = $state(false);
	const shown = $derived(
		results.shown === null
			? null
			: (JSON.parse(results.shown) as [Ast, string, boolean, boolean, boolean])
	);
	// The counts stand on the tabs, so they're asked for with every query; the filters load on opening.
	const wanted = $derived(shown !== null);

	let Rail = $state<typeof import('./FacetRail.svelte').default>();
	let Sheet = $state<typeof import('$lib/ui/overlays/Sheet.svelte').default>();
	$effect(() => {
		if (wanted && open && !loaded(Rail))
			void part(import('./FacetRail.svelte')).then((c) => (Rail = c));
	});

	// "Show more" per facet (up to 100 values), kept across queries.
	let more = $state.raw<ReadonlySet<string>>(new Set());
	const limits = $derived(Object.fromEntries([...more].map((name) => [name, MORE])));
	function setMore(name: string, on: boolean) {
		more = new Set(on ? [...more, name] : [...more].filter((n) => n !== name));
	}

	// The counts for the rows shown, on their snapshot.
	const live = createFacets();
	$effect(() => {
		if (!wanted || !shown) return;
		const [ast, sort, hidden, , browse] = shown;
		void live.load({ ast, sort, hidden, browse, lease: results.lease, limits });
	});
	// A resubmit of the shown query asks again for counts refused because pattern searches are off
	// (the rail shows none, and no Retry). W5 parses it again, so its AST is new though the query
	// isn't; the rows' query and lease don't move, so the effect above wouldn't run. Only W5's AST
	// is read: the answer can't run this again.
	$effect(() => {
		const now = JSON.stringify(search.ast);
		untrack(() => {
			if (wanted && live.error?.reason === 'regex_off' && now === JSON.stringify(shown?.[0]))
				void live.retry();
		});
	});

	// What a click edits: the newest query, never the rows' (`shown` changes only when /search
	// answers, so two quick clicks, or a click after a new query failed, would edit a stale one).
	// The edit handed to W5 counts until W5's query moves (pending.svelte.ts), then W5's parsed
	// query; the rows' query only while W5 has none (a parse error).
	const pending = createPending({ ast: () => search.ast, text: () => search.text });
	const base = $derived(pending.value ?? search.ast ?? shown?.[0] ?? null);

	// The bottom sheet's staged query and its own counts (no lease: it isn't a shown query).
	let staged = $state.raw<Ast | null>(null);
	const preview = createFacets();
	// Staging only once the staged query differs from the shown one: until then the live counts
	// are the right ones, and no second request is needed.
	const staging = $derived(
		mode === 'bottom' &&
			open &&
			staged !== null &&
			JSON.stringify(staged) !== JSON.stringify(shown?.[0] ?? null)
	);
	$effect(() => {
		if (!staging || !shown) return;
		const [, sort, hidden, , browse] = shown;
		void preview.load({ ast: staged, sort, hidden, browse, lease: null, limits });
	});
	const view = $derived(staging ? (preview.data ?? live.data) : live.data);
	const viewAst = $derived(staging ? staged : base);

	function apply(next: Ast) {
		ensureSearchPath();
		pending.set(next);
		search.setAst(next).catch(() => pending.drop(next)); // W5 kept its query: edit that one
	}
	// The window event ResultRow sends (results/badges.ts `ROW_FILTER`; spelled out here, not imported:
	// a module both chunks import would be split into a chunk of its own).
	const ROW_FILTER = 'ls-row-filter';
	// A row's badge was clicked (ResultRow): the same edit as that value's click in the rail, applied
	// at once whatever mode the rail is in (the click is the person's answer, nothing to stage).
	onMount(() => {
		const onBadge = (e: Event) => {
			const { facet, value } = (e as CustomEvent<{ facet: string; value: string }>).detail;
			const field = fieldOf(facet);
			// Add only: a badge says "Filter by X", so a click on a value already in the query keeps it.
			if (field && !selection(base, field).include.includes(value))
				apply(toggleValue(base, field, value));
		};
		addEventListener(ROW_FILTER, onBadge);
		return () => removeEventListener(ROW_FILTER, onBadge);
	});
	function change(next: Ast) {
		if (mode === 'bottom') staged = next;
		else apply(next);
	}
	async function openSheet() {
		staged = base;
		void preview.load({ ast: null, sort: '', hidden: false, lease: null }); // forget the last session's
		try {
			Sheet ??= (await import('$lib/ui/overlays/Sheet.svelte')).default;
		} catch {
			return missed();
		}
		open = true;
	}
	function show() {
		if (staged) apply(staged);
		open = false;
	}

	const count = $derived(chipClauses(search.ast).length);
	const TYPE = fieldOf('type')!;
	const types = $derived((live.data?.facets.type?.values ?? []).slice(0, 7));
	const typed = $derived(selection(base, TYPE).include);
	/** One kind, or all: a tab replaces what was chosen; Filters can still choose several. */
	function pickType(value: string | null) {
		const cleared = clearField(base, TYPE);
		apply(value === null ? cleared : toggleValue(cleared, TYPE, value));
	}
	// The counted query's counts once they're in: none while they load, or after the request failed
	// (the counts a store still holds then are its last query's: the last staged one, or for the live
	// store the last shown one).
	const settled = $derived.by(() => {
		const c = staging ? preview : live;
		return !c.loading && !c.error && c.data;
	});
	const showLabel = $derived.by(() => {
		const d = settled;
		if (!d) return m.search_facets_show_results({ count: '…' });
		return d.total === 1 && !d.total_approx
			? m.search_facets_show_results_one()
			: m.search_facets_show_results({
					count: formatCount({ value: d.total, approx: d.total_approx }, locale)
				});
	});
	// §10.13: a staged click's only feedback is this count, so it is said politely once it settles.
	const said = $derived(staging && settled ? showLabel : '');
</script>

{#snippet rail()}
	{#if Rail}
		<Rail
			data={view}
			ast={viewAst}
			error={staging ? preview.error : live.error}
			{more}
			onmore={setMore}
			onchange={change}
			onretry={() => void (staging ? preview.retry() : live.retry())}
		/>
	{/if}
{/snippet}

<!-- The kinds of torrent, as the page's tabs: the `type` facet, one value at a time. -->
{#if shown && types.length}
	<div
		class="section-tabs tablist look-types"
		role="group"
		aria-label={m.look_type_label()}
		use:portal={'#type-slot'}
	>
		{#each [null, ...types] as t (t?.value ?? '')}
			{@const on = t ? typed.length === 1 && typed[0] === t.value : typed.length === 0}
			<button
				type="button"
				aria-pressed={on}
				data-testid="type-{t?.value ?? 'all'}"
				onclick={() => pickType(t?.value ?? null)}
				>{t ? valueLabel('type', t.value, locale, t.label) : m.look_type_all()}{#if t}<span
						class="tab-count">{formatCompact(t.count, locale)}</span
					>{/if}</button
			>
		{/each}
	</div>
{/if}
<!-- A pasted link shows the Filters button from the start, before the rows: they can't move. -->
{#if shown || search.q}
	<div class="look-contents" use:portal={'#filter-slot'} data-testid="facet-host">
		{#if mode === 'rail'}
			<button
				type="button"
				class="pill"
				popovertarget="look-filters"
				data-active={count || undefined}
				data-testid="facet-open"
				><Icon name="filter" size={16} />{m.look_filters()}{#if count}<span class="pill-count"
						>{formatCount(count, locale)}</span
					>{/if}</button
			>
			<!-- A dialog in the top layer; every click applies at once, as in the rail it was. -->
			<section
				id="look-filters"
				popover="auto"
				class="panel browse-popover look-filters"
				aria-label={m.search_facets_label()}
				ontoggle={(e) => (open = e.newState === 'open')}
			>
				{@render rail()}
			</section>
		{:else}
			<button
				type="button"
				class="pill"
				data-active={count || undefined}
				onclick={() => void openSheet()}
				data-testid="facet-open"
				><Icon name="filter" size={16} />{m.look_filters()}{#if count}<span class="pill-count"
						>{formatCount(count, locale)}</span
					>{/if}</button
			>
		{/if}
	</div>
	{#if Sheet && mode !== 'rail'}
		<Sheet
			bind:open
			side={mode === 'left' ? 'left' : 'bottom'}
			title={m.search_facets_label()}
			closeLabel={m.search_facets_close()}
		>
			{@render rail()}
			<p class="sr-only" aria-live="polite">{said}</p>
			{#snippet footer()}
				{#if mode === 'bottom'}
					<Button variant="primary" onclick={show} data-testid="facet-show">{showLabel}</Button>
				{/if}
			{/snippet}
		</Sheet>
	{/if}
{/if}
