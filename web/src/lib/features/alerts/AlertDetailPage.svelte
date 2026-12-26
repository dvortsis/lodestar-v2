<script lang="ts">
	import { PAGE_BODY, PAGE_FRAME, PAGE_H1, PAGE_HEADER } from '$lib/ui/layout/classes';
	import { resolve } from '$app/paths';
	// One alert (§10.8): the saved search's header and its alerts, newest first, with a "New
	// since …" mark where the server's `read` flags change. New alerts never move the list under
	// the reader: an event only raises the "N new · Show" banner (§10.4's Live rule).
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { onMount, tick } from 'svelte';
	import IconTrash from '~icons/ph/trash-bold';
	import IconPause from '~icons/ph/pause-bold';
	import IconSearch from '~icons/ph/magnifying-glass-bold';
	import { events } from '$lib/state/events.svelte';
	import { formatCount, formatDateTime } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { showBidi } from '$lib/util/bidi';
	import Badge from '$lib/ui/labels/Badge.svelte';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import Skeleton from '$lib/ui/feedback/Skeleton.svelte';
	import { toast } from '$lib/ui/feedback/toasts.svelte';
	import { createPageScroll } from '$lib/ui/lists/page-scroll.svelte';
	import VirtualList from '$lib/ui/lists/VirtualList.svelte';
	import { FOCUS_RING, TARGET_MIN } from '$lib/ui/classes';
	import { copyText } from '$lib/util/clipboard';
	import {
		alertsPath,
		feedPath,
		notificationsPath,
		searchPath,
		settingsSecurityPath,
		torrentPath,
		type AlertRow,
		type SavedSearch
	} from './api';
	import { createAlertDetail } from './detail.svelte';
	import { throttled } from './throttle';
	import ResultRow, { rowHeightOf } from '$lib/features/search/results/ResultRow.svelte';
	import '$lib/features/search/results/row.css';
	import RelativeTime from '$lib/ui/labels/RelativeTime.svelte';
	import ChannelBadges from './ChannelBadges.svelte';
	import { NOTIFICATIONS_LINK_ENABLED } from './notifications-link';
	import PauseToggle from './PauseToggle.svelte';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	let { id }: { id: number } = $props();

	// Moving from one alert to another starts clean: the state follows the id.
	const d = $derived(createAlertDetail(id));
	const locale = $derived(currentLocale());
	// The shared result row (S-search-2) in the URL's density (§10.3), as Search and Discover.
	const density = $derived(
		page.url.searchParams.get('density') === 'compact' ? 'compact' : 'comfortable'
	);
	// The row's fixed height (§10.1). The list still measures, for the "since you last looked"
	// divider; an alert row measures exactly this.
	const rowHeight = $derived(rowHeightOf(density));

	$effect(() => {
		void d.load();
		return () => d.cancel();
	});
	// Subscribe once there is data (see the list page: the shell's 401 hand-off comes first).
	const loaded = $derived(d.search !== undefined);
	$effect(() => {
		if (!loaded) return;
		return events.on(
			'alerts',
			(event) => {
				if (event.saved_search === id) d.refreshSoon();
			},
			{ onResync: () => d.refreshSoon() }
		);
	});

	// --- the list: alerts and, once, the mark ---------------------------------------------
	type Item =
		{ kind: 'alert'; key: string; row: AlertRow } | { kind: 'mark'; key: string; at: number };
	const items = $derived.by<Item[]>(() => {
		const out: Item[] = d.rows.map((row) => ({ kind: 'alert', key: `a${row.id}`, row }));
		if (d.mark) out.splice(d.mark.before, 0, { kind: 'mark', key: 'mark', at: d.mark.at });
		return out;
	});

	let active = $state(0);

	function open(_: number, item: Item) {
		if (item.kind !== 'alert') return;
		const path = torrentPath(item.row.torrent.hash);
		// eslint-disable-next-line svelte/no-navigation-without-resolve -- torrentPath() resolves
		if (path) void goto(path);
	}

	// j / k step through the alerts (registered below), skipping the mark.
	let listEl = $state<HTMLElement>();
	async function step(by: 1 | -1) {
		let next = active + by;
		if (items[next]?.kind === 'mark') next += by;
		if (next < 0 || next >= items.length) return;
		active = next;
		await tick();
		await tick();
		listEl?.querySelector<HTMLElement>(`[data-index="${next}"]`)?.focus();
	}
	// onMount, not $effect: registering writes the registry's version, and an effect that reads and
	// writes the same state loops. Loaded after mount (commands.ts): the key registry stays out of
	// the page's first view.
	onMount(() => {
		let off: (() => void) | undefined;
		let gone = false;
		void import('./commands').then(
			({ registerAlertDetailCommands }) => {
				if (!gone) off = registerAlertDetailCommands((by) => void step(by));
			},
			() => {}
		); // Shortcuts only: the page works without them.
		return () => {
			gone = true;
			off?.();
		};
	});

	// --- the banner and its polite, throttled announcement ----------------------------------
	const LIVE_THROTTLE_MS = 10_000;
	let announcement = $state('');
	const bannerText = (n: number) =>
		n === 1 ? m.alerts_banner_one() : m.alerts_banner_many({ count: formatCount(n, locale) });
	const announce = throttled<string>(LIVE_THROTTLE_MS, (text) => (announcement = text));
	$effect(() => {
		if (d.fresh > 0) announce.set(bannerText(d.fresh));
		else announce.reset('');
	});
	$effect(() => () => announce.cancel());

	// --- pause, delete ------------------------------------------------------------------------
	let DeleteDialog = $state<typeof import('./DeleteAlertDialog.svelte').default>();
	let deleteOpen = $state(false);
	async function openDelete() {
		try {
			DeleteDialog ??= (await import('./DeleteAlertDialog.svelte')).default;
		} catch {
			toast.push({ kind: 'error', text: m.alerts_error_load() });
			return;
		}
		deleteOpen = true;
	}
	function deleted(s: Pick<SavedSearch, 'name'>) {
		toast.push({ kind: 'success', text: m.alerts_deleted({ name: s.name }) });
		// eslint-disable-next-line svelte/no-navigation-without-resolve -- alertsPath() resolves
		void goto(alertsPath());
	}

	// The whole address, as this browser reaches the server: a reader can't use a bare path.
	const feed = $derived(d.search?.rss ? location.origin + feedPath(d.search.id) : undefined);
	async function copyFeed() {
		const ok = (await copyText(feed!)) === 'copied';
		if (ok) toast.push({ kind: 'success', text: m.alerts_feed_copied() });
		else toast.push({ kind: 'error', text: m.alerts_feed_copy_failed() });
		if (!ok) document.querySelector<HTMLInputElement>('#alert-feed')?.select();
	}
	const loadingFirst = $derived(d.loading && d.search === undefined);
	// A load that ends within 300 ms shows no skeleton (no flash); the space is held meanwhile.
	let slow = $state(false);
	$effect(() => {
		if (!loadingFirst) return;
		const t = setTimeout(() => (slow = true), 300);
		return () => clearTimeout(t);
	});

	pageTitle(() => showBidi(d.search?.name ?? m.alerts_title()));
</script>

{#snippet back()}
	<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- alertsPath() resolves -->
	<a class="ls-focus target w-fit text-primary underline" href={alertsPath()}>{m.alerts_back()}</a>
{/snippet}

{#if !d.search && d.error?.code === 'saved_search_not_found'}
	<!-- Loaded only then. -->
	{#await import('./MissingAlert.svelte') then Missing}
		<Missing.default />
	{:catch}
		<div class={PAGE_FRAME}>
			<div class="al-missing">
				<h1 class={PAGE_H1} tabindex="-1">{m.alerts_not_found_title()}</h1>
				<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- alertsPath() resolves -->
				<a href={alertsPath()} class="btn btn-primary">{m.alerts_back()}</a>
			</div>
		</div>
	{/await}
{:else}
	<div class={PAGE_FRAME} data-page-frame="">
		<section class={PAGE_BODY} aria-busy={d.loading || undefined}>
			{#if d.error && !d.search}
				<div class="al-missing">
					{@render back()}
					<h1 class={PAGE_H1} tabindex="-1">{m.alerts_title()}</h1>
					<Banner kind="error">
						{m.alerts_error_load()}
						{#snippet action()}
							<Button dense onclick={() => void d.load()}>{m.alerts_retry()}</Button>
						{/snippet}
					</Banner>
				</div>
			{:else}
				<header class="al-header">
					{@render back()}
					<div class={PAGE_HEADER}>
						<div class="al-title-row">
							<h1 class={PAGE_H1} tabindex="-1" data-testid="alert-name">
								{d.search ? d.search.name : m.alerts_title()}
							</h1>
							{#if d.search?.paused}
								<Badge variant="warning"
									><IconPause class="size-4 shrink-0" aria-hidden="true" /><span
										data-testid="alert-paused">{m.alerts_paused()}</span
									></Badge
								>
							{/if}
						</div>
						<a
							class="link ls-focus target w-fit justify-start text-small"
							href="{resolve('/help')}/alerts">{m.help_link_alert()}</a
						>
					</div>
					{#if d.search}
						{@const s = d.search}
						<div class="al-query">
							{#if s.q.trim() === ''}
								<span class="al-muted">{m.alerts_query_all()}</span>
							{:else}
								<Mono wrap>{s.q}</Mono>
							{/if}
							<!-- eslint-disable svelte/no-navigation-without-resolve -- searchPath() resolves -->
							<a
								href={searchPath(s)}
								class="btn btn-outline btn-sm border-field-border {FOCUS_RING} {TARGET_MIN}"
								data-testid="alert-open-search"
								><IconSearch class="size-4" aria-hidden="true" />{m.alerts_open_in_search()}</a
							>
							<!-- eslint-enable svelte/no-navigation-without-resolve -->
						</div>
						<div class="al-meta">
							<span data-testid="alert-opened-unread"
								>{m.alerts_new_count({ count: formatCount(d.opened, locale) })}</span
							>
							<ChannelBadges search={s} />
							<!-- Active and Delete together, under the query (DR-a-18). -->
							<div class="al-actions" data-testid="alert-actions">
								<PauseToggle search={s} onUpdated={(u) => d.replace(u)} />
								<Button
									variant="quiet"
									dense
									aria-label={m.alerts_delete_aria({ name: s.name })}
									onclick={() => void openDelete()}
									data-testid="alert-delete"
								>
									<IconTrash class="size-4" aria-hidden="true" />{m.alerts_delete()}
								</Button>
							</div>
						</div>
						{#if NOTIFICATIONS_LINK_ENABLED}
							<!-- eslint-disable svelte/no-navigation-without-resolve -- notificationsPath() resolves -->
							<a
								class="link ls-focus target w-fit text-small"
								href={notificationsPath()}
								data-testid="alert-notifications-link">{m.alerts_notify_phone()}</a
							>
							<!-- eslint-enable svelte/no-navigation-without-resolve -->
						{/if}
						{#if feed}
							<div class="al-feed">
								<label class="al-feed-label" for="alert-feed">{m.alerts_feed_label()}</label>
								<div class="al-copy flex flex-wrap gap-2">
									<Input
										id="alert-feed"
										mono
										readonly
										value={feed}
										class="min-w-0 flex-1"
										onfocus={(e) => e.currentTarget.select()}
										data-testid="alert-feed"
									/>
									<Button onclick={copyFeed} data-testid="alert-feed-copy"
										>{m.alerts_feed_copy()}</Button
									>
								</div>
								<p class="al-muted">
									{m.alerts_feed_help()}
									<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- settingsSecurityPath() resolves -->
									<a href={settingsSecurityPath()} class="al-link">{m.alerts_feed_help_link()}</a>.
								</p>
							</div>
						{/if}
					{:else if loadingFirst}
						<Skeleton lines={2} />
					{/if}
				</header>

				{#if d.error && d.search}
					<Banner kind="error">
						{m.alerts_error_refresh()}
						{#snippet action()}
							<Button dense onclick={() => void d.retry()}>{m.alerts_retry()}</Button>
						{/snippet}
					</Banner>
				{/if}

				{#if d.fresh > 0}
					<Banner kind="info">
						<span data-testid="alert-banner">{bannerText(d.fresh)}</span>
						{#snippet action()}
							<Button dense onclick={() => void d.show()} data-testid="alert-show"
								>{m.alerts_show()}</Button
							>
						{/snippet}
					</Banner>
				{/if}
				<div class="sr-only" role="status" aria-live="polite" data-testid="alert-live">
					{announcement}
				</div>

				{#if loadingFirst}
					<div class="al-skeleton" data-testid="alert-skeleton">
						{#if slow}
							{#each [0, 1, 2] as n (n)}
								<Skeleton class="al-skeleton-row" />
							{/each}
						{/if}
					</div>
				{/if}
				{#if d.search}
					{#if items.length === 0 && !d.loading}
						<p class="al-empty" data-testid="alert-empty">
							{d.search.paused ? m.alerts_empty_detail_paused() : m.alerts_empty_detail()}
						</p>
					{:else}
						<div class="al-list" bind:this={listEl}>
							<VirtualList
								{items}
								role="grid"
								getKey={(it) => it.key}
								label={m.alerts_matches_label({ name: d.search.name })}
								estimateSize={rowHeight}
								measureRows
								pageScroll={createPageScroll()}
								bind:activeIndex={active}
								onActivate={open}
								hasMore={d.hasMore}
								loadingMore={d.loadingMore}
								onLoadMore={() => void d.loadMore()}
								loadMoreLabel={m.alerts_loading()}
							>
								{#snippet row(it)}
									{#if it.kind === 'mark'}
										<div role="gridcell" class="al-divider-cell">
											<h2 class="al-divider" data-testid="alert-divider">
												{m.alerts_divider({ time: formatDateTime(it.at, locale) })}
											</h2>
										</div>
									{:else}
										<div role="gridcell" style:height="{rowHeight}px">
											<ResultRow hit={it.row.torrent} {density} testid="alert-row-{it.row.id}">
												{#snippet extra()}
													<span data-testid="alert-row-{it.row.id}-matched"
														>{m.alerts_matched()} <RelativeTime seconds={it.row.created_at} /></span
													>
												{/snippet}
											</ResultRow>
										</div>
									{/if}
								{/snippet}
							</VirtualList>
						</div>
						{#if d.moreError}
							<Banner kind="error">
								{m.alerts_error_more()}
								{#snippet action()}
									<Button dense onclick={() => void d.retryMore()}>{m.alerts_retry()}</Button>
								{/snippet}
							</Banner>
						{/if}
					{/if}
				{/if}
			{/if}
		</section>
	</div>
{/if}

{#if DeleteDialog && d.search}
	<DeleteDialog bind:open={deleteOpen} search={d.search} onDeleted={deleted} />
{/if}

<style>
	.al-header {
		display: flex;
		flex-direction: column;
		gap: calc(var(--spacing) * 3);
	}
	.al-title-row {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: calc(var(--spacing) * 3);
	}
	.al-query,
	.al-actions,
	.al-meta {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		gap: calc(var(--spacing) * 3);
	}
	.al-meta {
		column-gap: calc(var(--spacing) * 6);
	}
	.al-feed {
		display: flex;
		flex-direction: column;
		gap: calc(var(--spacing) * 1);
		max-inline-size: var(--manuscript-width);
	}
	/* On a phone Copy goes under the address, which needs the width. */
	.al-copy :global(input) {
		flex-basis: 20rem;
	}
	.al-feed-label {
		font-size: var(--text-small);
		line-height: var(--text-small--line-height);
		font-weight: var(--font-weight-medium);
	}
	.al-muted {
		margin: 0;
		color: var(--color-muted-text);
		font-size: var(--text-small);
		line-height: var(--text-small--line-height);
	}
	.al-link {
		text-decoration: underline;
		text-underline-offset: calc(var(--spacing) * 1);
	}
	.al-missing {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: calc(var(--spacing) * 3);
	}
	.al-skeleton {
		display: flex;
		flex-direction: column;
		gap: calc(var(--spacing) * 2);
		min-block-size: calc(var(--row-height-comfortable) * 3 + var(--spacing) * 4);
	}
	.al-skeleton :global(.al-skeleton-row) {
		block-size: var(--row-height-comfortable);
	}
	/* A row's visually hidden text (an absolutely placed span) must not widen the scroll height. */
	.al-list [role='gridcell'] {
		contain: paint;
	}
	.al-empty {
		margin: 0;
		padding: calc(var(--spacing) * 6) 0;
		color: var(--color-muted-text);
	}
	.al-list {
		border: var(--border) solid var(--color-base-300);
		border-radius: var(--radius-box);
		background: var(--color-base-100);
		overflow: hidden;
	}
	.al-divider {
		/* One line, cut with an ellipsis. */
		block-size: calc(var(--spacing) * 10);
		padding-inline: calc(var(--spacing) * 4);
		overflow: hidden;
		white-space: nowrap;
		text-overflow: ellipsis;
		font-size: var(--text-small);
		line-height: calc(var(--spacing) * 9);
		font-weight: var(--font-weight-medium);
		background: var(--color-selected);
		border-block: var(--border) solid var(--color-primary);
	}
</style>
