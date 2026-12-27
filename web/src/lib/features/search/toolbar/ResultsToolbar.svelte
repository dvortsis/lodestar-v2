<script lang="ts">
	// The results toolbar (§10.4): parameters, kept apart from the filters, each one in the URL.
	// The count is visual only (2a's panel announces it); sort goes through W5, density is the
	// `density` parameter the rows read; Create alert opens the alerts' dialog, loaded on first use.
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { onMount } from 'svelte';
	import Icon from '$lib/kit/Icon.svelte';
	import { portal } from '$lib/kit/portal';
	import { toast } from '$lib/ui/feedback/toasts.svelte';
	import { formatCompact, formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { DEFAULT_SORT, search } from '$lib/state/search.svelte';
	import { ensureSearchPath } from '../query/path';
	import { searchTz } from '../query/zone';
	import { results } from '../results/results.svelte';
	import { selection } from '../bulk/selection.svelte';
	import { SORTS, VIEWS, sortValue, viewHref } from './toolbar';
	import { groupsCount } from '../collapse/count';
	import { PARAM, groupHref, groupedIn, grouping } from '../collapse/grouping.svelte';
	import { viewOf, type View } from './view';
	import { api } from '$lib/api/client';
	import type { components } from '$lib/api/schema';

	const id = $props.id();
	const locale = $derived(currentLocale());

	const sorts = $derived(SORTS.map((s) => ({ value: s.value, label: s.label() })));
	const sort = $derived(sortValue(search.sort));
	// The account's Appearance density is the default view. Like the rows, the toolbar reads it with
	// the URL, so a preference the shell applies late waits for the next query (view.ts).
	const pref = () => document.documentElement.dataset.density;
	// From the query string, so a new URL object with the same query (the drawer closing) re-reads nothing.
	const qs = $derived(page.url.search);
	const view = $derived(viewOf(qs, pref()));
	const VIEW_ICON = { list: 'list', compact: 'rows', table: 'table', cards: 'grid' } as const;
	// The account's choice, read once per visit: it applies from the next search (grouping.svelte.ts).
	onMount(() => void grouping.load());
	const viewLabels: Record<View, () => string> = {
		list: m.search_table_view_list,
		compact: m.search_toolbar_compact,
		table: m.search_table_view_table,
		cards: m.search_cards_option
	};

	const toggle = () => (selection.mode = !selection.mode);
	// The count of the rows shown: none while the first answer is out, or after it failed.
	const count = $derived.by(() => {
		if (results.status !== 'ready') return '';
		const n = results.hits.length === 0 ? 0 : results.total;
		const g = results.grouped;
		if (g.collapsed && g.groups !== undefined && n > 0)
			return groupsCount(g.groups, !!g.groups_approx, n, results.totalApprox, locale);
		if (results.totalApprox)
			return m.search_toolbar_count_about({ count: formatCompact(n, locale) });
		return n === 1
			? m.search_toolbar_count_one()
			: m.search_toolbar_count_other({ count: formatCount(n, locale) });
	});

	// "N hidden · Show" (§10.4, P7): matches a filter rule hid, as the server counts them for the
	// rows shown (POST /search/hidden). Asked once the rows have painted, so the first page never
	// waits for it; a newer query, sort or visibility aborts it, and a late answer is dropped. "Show"
	// adds exactly those (`hidden=true`); none to offer, or a failure, shows nothing. Its 44 px target
	// under a coarse pointer is padding taken back by a negative margin, so the line keeps its height.
	type Body = components['schemas']['SearchRequest'];
	let hidden = $state(0);
	$effect(() => {
		const q = results.query;
		hidden = 0;
		if (!q || q.hidden) return;
		const ctl = new AbortController();
		const frame = requestAnimationFrame(() =>
			api
				.post('/search/hidden', {
					// `tz` so `time:` counts the hours the rows match; the rest of a search's body is left
					// unset (the server ignores it here).
					body: { ast: q.ast, hidden: false, tz: searchTz() } as Body,
					signal: ctl.signal
				})
				.then((r) => {
					if (!ctl.signal.aborted) hidden = r.hidden_total ?? 0;
				})
				.catch(() => {})
		);
		return () => {
			cancelAnimationFrame(frame);
			ctl.abort();
		};
	});
	function showHidden() {
		ensureSearchPath();
		void search.setHidden(true);
		// The button goes with its count: focus the results it opened (as Skip to results does), not
		// the page.
		const region = document.getElementById('results');
		region?.setAttribute('tabindex', '-1');
		region?.focus();
	}

	// With the drawer open the URL is a shallow `/t/{hash}?…`: each write puts it back on /search
	// first (query/path.ts), which closes the drawer, rather than navigating to the detail page.
	function setSort(next: string) {
		ensureSearchPath();
		void search.setSort(next);
	}

	function setView(next: View) {
		ensureSearchPath();
		// A view parameter, not a search: it replaces the entry, so Back still walks searches.
		// eslint-disable-next-line svelte/no-navigation-without-resolve -- viewHref() keeps this page's own path
		void goto(viewHref(page.url, next, pref()), {
			replaceState: true,
			keepFocus: true,
			noScroll: true
		});
	}

	// "Group versions" (GS-5): pushed like a sort, so Back undoes it; remembered for the account.
	// As the panel reads it: the URL, else the account's choice the rows were asked with.
	const grouped = $derived(groupedIn(qs, grouping.applied));
	const unavailable = $derived(grouped && !!results.grouped.collapse_unavailable);
	async function setGrouped(on: boolean) {
		ensureSearchPath();
		const was = grouped;
		void grouping.remember(on);
		const opts = { keepFocus: true, noScroll: true };
		// The entry being left writes its own value out first, so Back restores it whatever the
		// account's choice is by then (the same rows: no new request).
		if (!new URLSearchParams(page.url.search).has(PARAM))
			// eslint-disable-next-line svelte/no-navigation-without-resolve -- groupHref() keeps this page's own path
			await goto(groupHref(page.url, was), { ...opts, replaceState: true });
		// eslint-disable-next-line svelte/no-navigation-without-resolve -- groupHref() keeps this page's own path
		await goto(groupHref(page.url, on), opts);
	}

	let Dialog = $state<typeof import('$lib/features/alerts/SaveSearchDialog.svelte').default>();
	let saving = $state(false);
	let open = $state(false);
	async function save() {
		saving = true;
		try {
			// Two hops on purpose: save-dialog.ts holds the dialog's preload list (see that file).
			Dialog ??= (await (await import('./save-dialog')).load()).default;
			open = true;
		} catch {
			// The dialog's chunk didn't load (offline, or a new version replaced it): say so.
			toast.push({ kind: 'error', text: m.search_toolbar_save_failed() });
		} finally {
			saving = false;
		}
	}
</script>

<!-- Always there, so the page bar keeps its height while the first answer is out. -->
<div class="view-controls" use:portal={'#tools-slot'} data-testid="results-toolbar">
	<button
		type="button"
		class="pill save-search"
		title={m.search_toolbar_save()}
		disabled={saving || results.status === 'empty'}
		onclick={() => void save()}
		><Icon name="bookmark" size={16} /><span>{m.search_toolbar_save()}</span></button
	>
	<button
		type="button"
		class="pill save-search"
		aria-pressed={selection.mode}
		title={m.search_bulk_mode()}
		disabled={results.status === 'empty'}
		data-testid="select-mode"
		onclick={toggle}><Icon name="check" size={16} /><span>{m.search_bulk_mode()}</span></button
	>
	<!-- On a phone the four views are one menu (kit/search/search.css shows one or the other). -->
	<label class="pill pill-select look-view-menu">
		<Icon name={VIEW_ICON[view]} size={16} /><span class="pill-value">{viewLabels[view]()}</span
		><Icon name="chevronDown" size={16} />
		<select
			aria-label={m.look_view_label()}
			value={view}
			onchange={(e) => setView(e.currentTarget.value as View)}
		>
			{#each VIEWS as v (v)}<option value={v}>{viewLabels[v]()}</option>{/each}
		</select>
	</label>
	<div class="view-toggles" role="group" aria-label={m.look_view_label()} data-testid="view-select">
		{#each VIEWS as v (v)}
			<button
				type="button"
				aria-pressed={view === v}
				aria-label={viewLabels[v]()}
				title={viewLabels[v]()}
				data-testid="view-{v}"
				onclick={() => setView(v)}
				><Icon name={VIEW_ICON[v]} /><span class="wide-label" aria-hidden="true"
					>{viewLabels[v]()}</span
				></button
			>
		{/each}
	</div>
	<button
		type="button"
		class="icon-button"
		aria-label={m.look_details()}
		title={m.look_details()}
		aria-expanded={'detail' in page.state}
		disabled={!results.hits.length}
		data-testid="details-toggle"
		onclick={() => dispatchEvent(new Event('look-details'))}><Icon name="panelRight" /></button
	>
</div>
<div class="look-contents" use:portal={'#sort-slot'}>
	<button
		type="button"
		class="pill"
		aria-pressed={grouped}
		aria-describedby={unavailable ? `${id}-ungrouped` : undefined}
		data-testid="group-versions"
		onclick={() => void setGrouped(!grouped)}
		><Icon name="layers" size={16} />{m.search_collapse_toggle()}</button
	>
	<label class="pill pill-select">
		<Icon name="sort" size={16} /><span class="pill-label">{m.look_sort()}</span><span
			class="pill-value">{sorts.find((s) => s.value === sort)?.label}</span
		><Icon name="chevronDown" size={16} />
		<select
			id="{id}-sort"
			aria-label={m.look_sort()}
			value={sort}
			onchange={(e) => setSort(e.currentTarget.value)}
		>
			{#each sorts as s (s.value)}<option value={s.value}>{s.label}</option>{/each}
		</select>
	</label>
</div>
{#if results.status !== 'empty'}
	<div class="result-count tb-count" data-testid="results-count">
		<span><strong>{count}</strong></span>
		{#if hidden > 0 && results.status === 'ready' && !results.refining}<span class="tb-hid"
				><span id="{id}-hidden" data-testid="results-hidden"
					>{m.search_toolbar_hidden({ count: formatCount(hidden, locale) })}</span
				>
				<button
					type="button"
					class="link-button"
					data-testid="results-hidden-show"
					aria-describedby="{id}-hidden"
					onclick={showHidden}>{m.search_toolbar_hidden_show()}</button
				></span
			>{/if}
		{#if unavailable}
			<!-- Owner §2.66: one line on why the rows came ungrouped. -->
			<span id="{id}-ungrouped" data-testid="group-versions-unavailable"
				>{m.search_collapse_unavailable()}</span
			>
		{/if}
	</div>
{/if}
{#if Dialog}
	<Dialog
		bind:open
		q={search.q}
		sort={search.sort === DEFAULT_SORT ? null : search.sort}
		onSaved={() => {}}
	/>
{/if}
