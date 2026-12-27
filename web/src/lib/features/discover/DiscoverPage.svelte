<script lang="ts">
	import { PAGE_BODY_FULL, PAGE_FRAME, PAGE_H1, PAGE_HEADER } from '$lib/ui/layout/classes';
	// Discover (§10.7): Newest with a tab per content type, then Rising and Recently resolved.
	// The URL is the state: `?type=<tab>` and `?density=`. Every count, section and the Adult rule
	// come from `GET /discover`; the client names, lays out and links, and never filters or counts.
	import { onMount, tick, untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import Info from '~icons/ph/info-bold';
	import { api } from '$lib/api/client';
	import { formatCompact, formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import type { Route } from '$lib/shell/nav';
	import { statusRef } from '$lib/shell/status-ref.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import StateScene from '$lib/shell/StateScene.svelte';
	import { FOCUS_RING, TARGET_MIN } from '$lib/ui/classes';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import EmptyState from '$lib/ui/feedback/EmptyState.svelte';
	import Skeleton from '$lib/ui/feedback/Skeleton.svelte';
	import { toast } from '$lib/ui/feedback/toasts.svelte';
	import { createPageScroll, onScreen } from '$lib/ui/lists/page-scroll.svelte';
	import VirtualList from '$lib/ui/lists/VirtualList.svelte';
	import { Discover, type HitGroup, type SearchHit } from './discover.svelte';
	import ResultRow, { rowHeightOf } from '$lib/features/search/results/ResultRow.svelte';
	import '$lib/features/search/results/row.css';
	import {
		knownTab,
		searchHref,
		tabHref,
		tabLabel,
		torrentHref,
		typeParam,
		TYPES,
		type Tab
	} from './tabs';
	import { unavailableText } from './unavailable';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	/** The page's query string: `type`, `density` and anything else, kept on every link. */
	let { search }: { search: URLSearchParams } = $props();

	/** §10.2: at most this many rows take part in the first-load reveal, 80 ms apart. */
	const REVEAL_ROWS = 8;
	/** Long enough for the last step and its fade; after it the rows are plain again. */
	const REVEAL_WINDOW_MS = 1500;

	const d = new Discover();
	const locale = $derived(currentLocale());
	const type = $derived(typeParam(search));
	const tab = $derived(knownTab(type));
	const density = $derived(search.get('density') === 'compact' ? 'compact' : 'comfortable');
	const rowHeight = $derived(rowHeightOf(density));
	const skeletonRows = Array.from({ length: 8 }, (_, i) => i);

	$effect(() => {
		const t = type;
		untrack(() => d.show(t));
	});
	$effect(() => () => d.destroy());

	// The Adult tab exists only while the server says "Show adult content" is on. Until it answers,
	// and on any error, the tab stays out; what `type=adult` shows is the server's call.
	let showAdult = $state(false);
	onMount(() => {
		const ctl = new AbortController();
		api
			.get('/settings/{section}', { path: { section: 'content' }, signal: ctl.signal })
			.then((res) => (showAdult = res.fields['show_adult']?.value === true))
			.catch(() => (showAdult = false));
		return () => ctl.abort();
	});
	const tabs = $derived([null, ...TYPES.filter((t) => t !== 'adult' || showAdult)]);

	// On a narrow screen the current tab can sit past the strip's edge (a link to `?type=other`).
	// Scroll the strip alone, never the page, so the tab shows whole and clear of the trailing fade
	// (the strip's scroll padding is the fade's width).
	let strip = $state<HTMLElement>();
	// Where the page itself last left the strip's scroll. Found anywhere else, the user has scrolled
	// the strip, and from then on only a new current tab moves it: the run after the Adult tab
	// arrives and the check after the fonts load are skipped, since they would undo that.
	let left = 0;
	let userScrolled = false;
	// The current tab the page last showed.
	let shown: Tab | undefined;
	const showCurrent = () => {
		const s = strip;
		const cur = s?.querySelector('[aria-current]');
		if (!s || !cur) return;
		const b = s.getBoundingClientRect();
		const t = cur.getBoundingClientRect();
		const end = t.right - b.right + (parseFloat(getComputedStyle(s).scrollPaddingInlineEnd) || 0);
		const by = Math.min(t.left - b.left, Math.max(0, end));
		if (by) s.scrollBy({ left: by });
		left = s.scrollLeft;
	};
	$effect(() => {
		// `tabs` too: the Adult tab, and with it `?type=adult`'s current tab, arrives late.
		if (!tabs.includes(tab as Tab)) return;
		// Before this run moves the strip: a scroll between two runs (say, before the Adult tab
		// arrived) is the user's too.
		userScrolled ||= strip?.scrollLeft !== left;
		// The same tab again (the Adult tab arrived) keeps the user's scroll; a new tab is shown.
		if (userScrolled && tab === shown) return;
		shown = tab;
		showCurrent();
		// The web fonts swap in late and change the tabs' widths: check again once they're in,
		// unless the user has scrolled the strip by then.
		void document.fonts?.ready.then(
			() => (userScrolled ||= strip?.scrollLeft !== left) || showCurrent()
		);
	});

	// In one column, Rising and Recently resolved come under Newest: rows that kept arriving at the
	// end would keep them out of reach, so there a button asks for more.
	let wide = $state(true);
	onMount(() => {
		const columns = window.matchMedia?.('(width >= 64rem)');
		if (!columns) return;
		wide = columns.matches;
		columns.onchange = () => (wide = columns.matches);
	});

	// --- the first-load reveal ------------------------------------------------------------------
	const reducedMotion = () =>
		typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
	let reveal = $state(false);
	$effect(() => {
		if (d.loads === 0 || !d.firstData || reducedMotion()) return;
		reveal = true;
		const timer = setTimeout(() => (reveal = false), REVEAL_WINDOW_MS);
		return () => clearTimeout(timer);
	});

	// --- derived copy ---------------------------------------------------------------------------
	const total = $derived.by(() => {
		const n = d.newest;
		if (!n) return '';
		return n.total_approx
			? formatCompact({ value: n.total, approx: true }, locale)
			: formatCount(n.total, locale);
	});
	const adultHidden = $derived(d.newest?.notices.includes('adult_hidden') ?? false);
	const empty = $derived(
		d.newest !== null && !adultHidden && d.newest.total === 0 && d.hits.length === 0
	);
	const showSkeleton = $derived(d.newest === null ? d.loading : d.slow);
	const lowerLabel = $derived(tab === undefined ? '' : tabLabel(tab).toLocaleLowerCase(locale));
	const announce = $derived(
		d.restarted
			? m.discover_error_restart()
			: d.switched && d.newest && !adultHidden
				? m.discover_newest_total_announce({ count: total, type: tabLabel(tab ?? null) })
				: ''
	);

	// --- opening a torrent and keys -------------------------------------------------------------
	function open(hit: SearchHit) {
		const href = torrentHref(hit.hash, search);
		if (href) void goto(resolve(href as Route));
	}

	let list = $state<{
		move(delta: number): void;
		moveTo(index: number, focus?: boolean): void;
		focusActive(): void;
	}>();
	let listBox = $state<HTMLElement>();
	// Under the rows: "Load more", or a failed page's Retry. Focus on one goes to the other when they
	// change places, and to the first new row when a page arrives. A reader who scrolled away meanwhile
	// isn't pulled back.
	let foot = $state<HTMLElement>();
	let had = 0;
	$effect.pre(() => {
		const from = had;
		had = d.hits.length;
		void [d.hasMore, d.moreFailed];
		if (!foot?.contains(document.activeElement)) return;
		const more = had > from;
		const here = onScreen(foot);
		void tick().then(() => {
			if (going) return; // below
			const next = foot?.querySelector('button');
			// Loading here is a list starting over: focus waits, for its first row.
			if (!here || d.loading) return (next ?? foot)?.focus({ preventScroll: true });
			if (more || !next) return list?.moveTo(from);
			next.focus();
			foot?.scrollIntoView?.({ block: 'nearest' }); // the message too, not only its button
		});
	});
	// The list started over, or couldn't: a line above its rows says so. The reader goes there from the
	// list's end, and the focus to row 1 (on "Load more" it would ask for page 2) or to the failure's
	// Retry. Where the focus is, is read before the rows change.
	let note = $state<HTMLElement>();
	let heading = $state<HTMLElement>();
	// Until the reader is there, the list still thinks it's at its end, and would ask for page 2.
	let going = $state(false);
	$effect.pre(() => {
		void d.loads;
		if (!d.restarted && !d.failure) return;
		const el = document.activeElement;
		const held = listBox?.contains(el) || foot?.contains(el) || (!!el && el === heading);
		going = true;
		void tick().then(() => {
			// The row first, focus or not, so the list has taken in the line above it.
			list?.moveTo(0, held && !d.failure);
			// No rows any more, or none to show.
			if (held && (d.failure || !list)) (note?.querySelector('button') ?? heading)?.focus();
			note?.scrollIntoView?.({ block: 'nearest' });
			requestAnimationFrame(() => (going = false)); // the scroll event comes first
		});
	});
	/** The next page. The line has been read once it is out of sight, where its going moves nothing. */
	function more() {
		if (note && !onScreen(note)) d.restarted = false;
		d.more();
	}
	function step(delta: number) {
		if (!list) return;
		if (listBox?.contains(document.activeElement)) list.move(delta);
		else list.focusActive();
	}
	// On demand, after mount: the key registry is not part of this route's first view. Only j/k
	// depend on it, and the registry bumps its own version state, which an effect would track.
	onMount(() => {
		let gone = false;
		let off: (() => void) | undefined;
		void Promise.all([import('$lib/keys'), import('./commands')]).then(
			([{ keys }, cmd]) => {
				if (!gone) off = cmd.registerDiscoverCommands(keys, step);
			},
			() => {
				if (!gone) toast.push({ text: m.discover_keys_unavailable() });
			}
		);
		return () => {
			gone = true;
			off?.();
		};
	});

	const linkButton = `btn btn-outline border-field-border ${FOCUS_RING} ${TARGET_MIN}`;
	const allSections: {
		id: string;
		group: HitGroup | null;
		title: () => string;
		how: () => string;
	}[] = $derived([
		{
			id: 'rising',
			group: d.rising,
			title: () => m.discover_rising(),
			how: () => m.discover_rising_how()
		},
		{
			id: 'resolved',
			group: d.resolved,
			title: () => m.discover_resolved(),
			how: () => m.discover_resolved_how()
		}
	]);
	// A section the server can't build yet (every `needs_*` reason) is left out, not shown as an empty
	// shell (§10.7, X-narrow-states); so is one still loading, so Newest's width doesn't change when the
	// answer arrives. Other reasons keep their short notice.
	const sections = $derived(
		allSections.flatMap((s) =>
			s.group !== null &&
			!(
				s.group.status === 'unavailable' &&
				(s.group.reason === null || s.group.reason.startsWith('needs_'))
			)
				? [{ ...s, group: s.group }]
				: []
		)
	);

	pageTitle(() => m.discover_title());
</script>

{#snippet failure()}
	<Banner kind="error">
		{m.discover_error_load()}
		{#snippet action()}
			<button
				type="button"
				class="btn btn-sm btn-outline border-field-border {FOCUS_RING} {TARGET_MIN}"
				onclick={() => {
					heading?.focus({ preventScroll: true }); // this button goes; row 1 takes it from there
					void d.retry();
				}}>{m.discover_retry()}</button
			>
		{/snippet}
	</Banner>
{/snippet}

<div class={PAGE_FRAME} data-page-frame="">
	<div class={PAGE_BODY_FULL}>
		<div class="contents" style:--row-h="{rowHeight}px">
			<header class={PAGE_HEADER}>
				<h1 class={PAGE_H1} tabindex="-1">{m.discover_title()}</h1>
				<a class="link ls-focus target w-fit text-small" href="{resolve('/help')}/discover"
					>{m.help_link_discover()}</a
				>
			</header>

			<nav aria-label={m.discover_tabs_label()} class="dsc-tabs-box" bind:this={strip}>
				<ul class="dsc-tabs">
					{#each tabs as t (t ?? 'all')}
						<li>
							<a
								href={resolve(tabHref(t, search) as Route)}
								aria-current={tab === t ? 'page' : undefined}
								class="dsc-tab {FOCUS_RING}"
								onfocus={(e) =>
									e.currentTarget.scrollIntoView({ block: 'nearest', inline: 'nearest' })}
								data-testid="discover-tab-{t ?? 'all'}">{tabLabel(t)}</a
							>
						</li>
					{/each}
				</ul>
			</nav>

			{#if d.failure === 'unknown_type'}
				<EmptyState
					headingLevel={3}
					title={m.discover_unknown_type_title()}
					text={m.discover_unknown_type_text()}
				>
					{#snippet action()}
						<a href={resolve(tabHref(null, search) as Route)} class={linkButton}
							>{m.discover_unknown_type_action()}</a
						>
					{/snippet}
				</EmptyState>
			{:else if d.failure === 'search_disabled'}
				<EmptyState
					headingLevel={3}
					title={m.discover_search_off_title()}
					text={m.discover_search_off_text()}
				>
					{#snippet action()}
						<a href={resolve('/settings/search')} class={linkButton}
							>{m.discover_search_off_action()}</a
						>
					{/snippet}
				</EmptyState>
			{:else}
				<div class="dsc-grid" class:dsc-solo={sections.length === 0}>
					<section class="dsc-panel" aria-labelledby="discover-newest-h" aria-busy={d.loading}>
						<header class="dsc-panel-head">
							<h2
								id="discover-newest-h"
								class="dsc-panel-title {FOCUS_RING}"
								tabindex="-1"
								bind:this={heading}
							>
								{m.discover_newest()}
							</h2>
							{#if d.newest && !adultHidden && !showSkeleton}
								<p class="dsc-total">
									<span data-testid="discover-newest-total">{total}</span>
									{m.discover_newest_unit()}
								</p>
							{/if}
							<a
								class="dsc-see-all target {FOCUS_RING}"
								href={resolve(searchHref(tab ?? null, search) as Route)}
								data-testid="discover-see-all">{m.discover_see_all()}</a
							>
						</header>
						<div class="sr-only" role="status" aria-live="polite" data-testid="discover-announce">
							{announce}
						</div>

						{#if d.failure === 'other'}
							<div class="dsc-notice-box" bind:this={note}>{@render failure()}</div>
						{:else if d.restarted && !showSkeleton}
							<div class="dsc-notice-box" bind:this={note} data-testid="discover-restarted">
								<Banner kind="info" live={false}>{m.discover_error_restart()}</Banner>
							</div>
						{/if}
						{#if showSkeleton}
							<div class="dsc-skeletons" data-testid="discover-skeleton">
								{#each skeletonRows as i (i)}
									<Skeleton class="dsc-skeleton-row" />
								{/each}
							</div>
						{:else if adultHidden}
							<div class="dsc-notice-box">
								<Banner kind="info" title={tabLabel('adult')}>
									{m.discover_adult_hidden()}
									{#snippet action()}
										<a
											href={resolve('/settings/content')}
											class="btn btn-sm btn-outline border-field-border {FOCUS_RING} {TARGET_MIN}"
											>{m.discover_adult_hidden_action()}</a
										>
									{/snippet}
								</Banner>
							</div>
						{:else if empty}
							{#if tab === null}
								{@const pill = statusRef.current?.pill}
								{@const waiting = pill?.kind === 'waiting'}
								{@const restarts = pill?.waits === 'restart'}
								<EmptyState
									headingLevel={3}
									title={waiting ? m.discover_waiting_title() : m.discover_empty_title()}
									text={waiting
										? restarts
											? m.discover_waiting_restart()
											: m.discover_waiting_text()
										: m.discover_empty_text()}
								>
									{#snippet illustration()}<StateScene id="empty_state_explore" />{/snippet}
									{#snippet action()}
										{#if waiting}
											<a href="{resolve('/welcome')}?next=/discover" class={linkButton}
												>{restarts ? m.discover_waiting_how() : m.discover_waiting_action()}</a
											>
										{:else}
											<a href={resolve('/insights')} class={linkButton}
												>{m.discover_empty_action()}</a
											>
										{/if}
									{/snippet}
								</EmptyState>
							{:else}
								<EmptyState
									title={m.discover_empty_tab_title({ type: lowerLabel })}
									text={m.discover_empty_tab_text()}
								>
									{#snippet action()}
										<a href={resolve(tabHref(null, search) as Route)} class={linkButton}
											>{m.discover_empty_tab_action()}</a
										>
									{/snippet}
								</EmptyState>
							{/if}
						{:else if d.hits.length > 0}
							<div class="dsc-list" bind:this={listBox}>
								<VirtualList
									bind:this={list}
									items={d.hits}
									getKey={(hit) => hit.hash}
									label={m.discover_newest_label()}
									estimateSize={rowHeight}
									totalCount={d.newest?.total_approx ? undefined : d.newest?.total}
									resetKey="{type}:{d.loads}"
									pageScroll={createPageScroll()}
									hasMore={wide && d.hasMore && !going}
									loadingMore={d.loadingMore}
									onLoadMore={more}
									loadMoreLabel={m.discover_loading_more()}
									onActivate={(_, hit) => open(hit)}
								>
									{#snippet row(hit, index)}
										<div
											class="dsc-cell"
											class:dsc-reveal={reveal && d.firstData && index < REVEAL_ROWS}
											style:--i={index}
											data-testid="discover-row-{hit.hash}"
										>
											<ResultRow {hit} {density} testid="discover-row-{hit.hash}" root={false} />
										</div>
									{/snippet}
								</VirtualList>
							</div>
							<div bind:this={foot} class="dsc-foot" tabindex="-1">
								{#if d.moreFailed}
									<Banner kind="error">
										{m.discover_error_more()}
										{#snippet action()}
											<button
												type="button"
												class="btn btn-sm btn-outline border-field-border {FOCUS_RING} {TARGET_MIN}"
												onclick={() => d.retryMore()}>{m.discover_retry()}</button
											>
										{/snippet}
									</Banner>
								{:else if !wide && d.hasMore}
									<button
										type="button"
										class={linkButton}
										aria-disabled={d.loadingMore}
										onclick={more}
										>{d.loadingMore
											? m.discover_loading_more()
											: m.search_results_load_more()}</button
									>
								{/if}
							</div>
						{/if}
					</section>

					{#if sections.length}<div class="dsc-side">
							{#each sections as s (s.id)}
								<section
									class="dsc-panel"
									aria-labelledby="discover-{s.id}-h"
									data-testid="discover-{s.id}"
								>
									<header class="dsc-panel-head">
										<h2 id="discover-{s.id}-h" class="dsc-panel-title">{s.title()}</h2>
									</header>
									{#if s.group.status === 'unavailable'}
										{@const why = s.group.reason ? unavailableText(s.group.reason) : null}
										<div class="dsc-unavailable" data-testid="discover-{s.id}-unavailable">
											<Info class="dsc-icon" aria-hidden="true" />
											<div>
												<p class="dsc-caption">{m.discover_unavailable_label()}</p>
												{#if why}<p>{why.text}</p>
													{#if why.action}<a
															class="dsc-inline-link target {FOCUS_RING}"
															href={resolve(why.action.href as Route)}>{why.action.label}</a
														>{/if}
												{/if}
											</div>
										</div>
									{:else}
										<p class="dsc-how">{s.how()}</p>
										<ul class="dsc-plain" aria-label={s.title()}>
											{#each s.group.hits as hit (hit.hash)}
												{@const href = torrentHref(hit.hash, search)}
												<li style:height="{rowHeight}px">
													{#if href}
														<a
															href={resolve(href as Route)}
															class="dsc-row-link {FOCUS_RING}"
															data-testid="discover-{s.id}-{hit.hash}"
															><ResultRow
																{hit}
																{density}
																testid="discover-{s.id}-row-{hit.hash}"
															/></a
														>
													{:else}
														<ResultRow {hit} {density} testid="discover-{s.id}-row-{hit.hash}" />
													{/if}
												</li>
											{/each}
										</ul>
										{#if s.group.truncated}<p class="dsc-how">{m.discover_truncated()}</p>{/if}
									{/if}
								</section>
							{/each}
						</div>{/if}
				</div>
			{/if}
		</div>
	</div>
</div>

<style>
	@reference '../../../app.css';

	/*
	 * The tab strip scrolls sideways on a narrow screen. A fade on its trailing edge says there is
	 * more. It is static (no animation), so it shows in every browser and in a still capture. The
	 * list ends with padding as wide as the fade, so at the scroll end, and wherever nothing
	 * overflows, the fade covers only that padding and no tab is cut. A second, opaque mask layer
	 * over the bottom border keeps the rule running the full width.
	 */
	.dsc-tabs-box {
		--dsc-fade: calc(var(--spacing) * 10);
		max-width: 100%;
		overflow-x: auto;
		scroll-padding-inline-end: var(--dsc-fade);
		mask:
			linear-gradient(to right, black calc(100% - var(--dsc-fade)), transparent),
			linear-gradient(black 0 0) bottom / 100% var(--border) no-repeat;
		border-bottom: var(--border) solid var(--color-base-300);
	}
	/* The tab you are on is never faded: its label and focus ring keep their contrast. */
	.dsc-tabs-box:has(:focus-visible) {
		mask-image: none;
	}
	.dsc-tabs {
		display: flex;
		gap: calc(var(--spacing) * 1);
		width: max-content;
		min-width: 100%;
		margin: 0;
		padding: 0 var(--dsc-fade) 0 0;
		list-style: none;
	}
	/* Under a coarse pointer app.css's 44 px target applies instead; a scoped rule would beat it. */
	@media (pointer: fine) {
		.dsc-tab {
			min-height: var(--control-height);
		}
	}
	.dsc-tab {
		display: inline-flex;
		align-items: center;
		box-sizing: border-box;
		padding-inline: calc(var(--spacing) * 3);
		border-bottom: calc(var(--spacing) * 0.5) solid transparent;
		white-space: nowrap;
		color: var(--color-muted-text);
		font-size: var(--text-body);
	}
	.dsc-tab:focus-visible,
	.dsc-row-link:focus-visible {
		outline-offset: calc(var(--focus-ring-width) * -1);
	}
	.dsc-tab:hover {
		color: var(--color-base-content);
	}
	.dsc-tab[aria-current='page'] {
		color: var(--color-base-content);
		border-bottom-color: var(--color-primary);
		font-weight: var(--font-weight-semibold);
	}
	.dsc-grid {
		display: grid;
		grid-template-columns: minmax(0, 1fr);
		gap: calc(var(--spacing) * 6);
		align-items: start;
	}
	@variant x-large {
		.dsc-grid:not(.dsc-solo) {
			grid-template-columns: minmax(0, 2fr) minmax(0, 1fr);
		}
	}
	.dsc-side {
		display: flex;
		flex-direction: column;
		gap: calc(var(--spacing) * 6);
		min-width: 0;
	}
	.dsc-panel {
		min-width: 0;
		border: var(--border) solid var(--color-base-300);
		border-radius: var(--radius-box);
		background: var(--color-base-100);
		overflow: hidden;
	}
	.dsc-panel-head {
		display: flex;
		flex-wrap: wrap;
		align-items: baseline;
		gap: calc(var(--spacing) * 1) calc(var(--spacing) * 3);
		padding: calc(var(--spacing) * 3) calc(var(--spacing) * 4);
	}
	.dsc-panel-title {
		font-size: var(--text-title);
		line-height: var(--text-title--line-height);
		font-weight: var(--font-weight-semibold);
	}
	.dsc-total {
		color: var(--color-muted-text);
		font-size: var(--text-body);
		font-variant-numeric: tabular-nums;
	}
	.dsc-see-all,
	.dsc-inline-link {
		color: var(--color-primary);
		text-decoration: underline;
		font-size: var(--text-body);
	}
	.dsc-see-all {
		margin-inline-start: auto;
	}
	.dsc-notice-box {
		padding: 0 calc(var(--spacing) * 4) calc(var(--spacing) * 3);
	}
	.dsc-foot:not(:empty) {
		display: flex;
		justify-content: center;
		padding: calc(var(--spacing) * 3);
	}
	.dsc-cell {
		position: relative;
		height: 100%;
	}
	.dsc-skeletons {
		display: flex;
		flex-direction: column;
		gap: calc(var(--spacing) * 1);
		padding: 0 calc(var(--spacing) * 4) calc(var(--spacing) * 4);
	}
	.dsc-skeletons :global(.dsc-skeleton-row) {
		height: var(--row-h);
	}
	.dsc-how {
		padding: 0 calc(var(--spacing) * 4) calc(var(--spacing) * 3);
		color: var(--color-muted-text);
		font-size: var(--text-small);
	}
	.dsc-plain {
		margin: 0;
		padding: 0;
		list-style: none;
	}
	.dsc-plain li {
		box-shadow: inset 0 var(--border) 0 var(--color-base-300); /* no height, as in row.css */
	}
	.dsc-row-link {
		display: block;
		height: 100%;
		color: inherit;
		text-decoration: none;
	}
	.dsc-row-link:hover {
		background: var(--color-hover);
	}
	.dsc-unavailable {
		display: flex;
		gap: calc(var(--spacing) * 3);
		padding: 0 calc(var(--spacing) * 4) calc(var(--spacing) * 4);
		color: var(--color-muted-text);
		font-size: var(--text-body);
	}
	.dsc-unavailable :global(.dsc-icon) {
		flex: none;
		width: var(--icon-size-nav);
		height: var(--icon-size-nav);
	}
	.dsc-caption {
		font-size: var(--text-caption);
		font-weight: var(--font-weight-semibold);
		text-transform: none;
	}

	/*
	 * The first-load reveal (§10.2). The rows stay readable and focusable from the start; a cover in
	 * the panel's own colour fades off each of the first rows in turn (the row's own opacity never
	 * changes, so contrast checks still see the real text colour), with a short rise.
	 */
	@media (prefers-reduced-motion: no-preference) {
		.dsc-reveal {
			animation: discover-rise calc(var(--duration-fast) * 2) var(--ease-out) backwards;
			animation-delay: calc(var(--duration-stagger) * var(--i));
		}
		.dsc-reveal::after {
			content: '';
			position: absolute;
			inset: 0;
			pointer-events: none;
			background: var(--color-base-100);
			animation: discover-uncover calc(var(--duration-fast) * 2) var(--ease-out) both;
			animation-delay: calc(var(--duration-stagger) * var(--i));
		}
	}
	@keyframes discover-rise {
		from {
			transform: translateY(calc(var(--spacing) * 1));
		}
	}
	@keyframes discover-uncover {
		from {
			opacity: 1;
		}
		to {
			opacity: 0;
		}
	}
</style>
