<script lang="ts">
	// Settings → Workers (§19.7, WK-16; UI review 02 §5.7): is each worker healthy, and what to do
	// about the one that isn't. Problems first; a table from 640 px, cards below. A worker's details
	// and actions are in its drawer; adding one is a dialog. It shows only what the server says: a
	// failed read leaves the last list on screen with a sentence in plain words.
	import { onDestroy, onMount } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { FOCUS_RING } from '$lib/ui/classes';
	import { PAGE_H1 } from '$lib/ui/layout/classes';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import EmptyState from '$lib/ui/feedback/EmptyState.svelte';
	import Skeleton from '$lib/ui/feedback/Skeleton.svelte';
	import { DASH, formatBytes, formatCompact, formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { opened } from '$lib/ui/part/opened';
	import { retryIn, startReason, type StartReason } from './start';
	import StatusLabel from './StatusLabel.svelte';
	import { sorted, type Worker } from './logic';
	import { WorkersStore } from './store.svelte';
	// The purpose line lives with the navigation icon (loaded once the navigation shows), so the
	// registry's preload list names one chunk for both rather than a third for the line alone.
	import { PURPOSE } from './icon';

	const store = new WorkersStore();
	onMount(() => store.start());
	onDestroy(() => store.stop());

	const locale = $derived(currentLocale());
	const list = $derived(store.list);
	const workers = $derived(list ? sorted(list.workers) : []);
	const allowed = $derived(list?.allowed === true);

	const nameOf = (w: Worker) => w.name ?? m.workers_unnamed({ id: String(w.id) });
	const rate = (w: Worker) => {
		const r = store.rates.get(w.id)?.processed;
		return r === null || r === undefined ? DASH : formatCompact(r, locale);
	};

	// The drawer follows the worker by id, so it shows each poll's values. A worker that leaves the
	// list while open (revoked, purged) keeps its last values on screen, marked gone, so a dialog's
	// result isn't lost with it; closing the drawer then lets it go.
	let openId = $state<number | null>(null);
	let drawerOpen = $state(false);
	let last = $state.raw<Worker | null>(null);
	const current = $derived(workers.find((w) => w.id === openId) ?? null);
	$effect(() => {
		if (current) last = current;
	});
	const selected = $derived(current ?? (openId !== null && last?.id === openId ? last : null));
	const gone = $derived(selected !== null && current === null);
	$effect(() => {
		if (!drawerOpen && gone) openId = null;
	});
	function show(w: Worker) {
		openId = w.id;
		last = w;
		drawerOpen = true;
	}
	let adding = $state(false);

	// A table from `large` (40rem, the 640 px breakpoint) up, cards below it (UI review 02 §5.7);
	// only one of the two is in the DOM, as on Alerts.
	const WIDE = '(min-width: 40rem)';
	let wide = $state(typeof matchMedia === 'function' && matchMedia(WIDE).matches);
	$effect(() => {
		if (typeof matchMedia !== 'function') return;
		const mq = matchMedia(WIDE);
		const onChange = () => (wide = mq.matches);
		onChange();
		mq.addEventListener('change', onChange);
		return () => mq.removeEventListener('change', onChange);
	});

	// Why the cluster port couldn't open, in Overview's words (X-cluster-start-retry), as one status
	// line on this screen. The words are this screen's own copy, so the two screens share only the
	// small `start.ts` and neither's chunk carries the other's messages.
	const REASONS: Record<StartReason, () => string> = {
		port_in_use: m.workers_start_reason_port_in_use,
		address: m.workers_start_reason_address,
		permission: m.workers_start_reason_permission,
		port: m.workers_start_reason_port,
		database: m.workers_start_reason_database,
		secrets: m.workers_start_reason_secrets,
		certificates: m.workers_start_reason_certificates,
		server: m.workers_start_reason_server
	};
	const startFailing = $derived.by(() => {
		const f = list?.start_failure;
		if (!f) return '';
		const at = retryIn(f.next_retry_at, Date.now() / 1000);
		return m.workers_start_failing({
			reason: REASONS[startReason(f)](),
			when: at
				? new Intl.RelativeTimeFormat(locale, { numeric: 'auto' }).format(at.value, at.unit)
				: m.workers_start_soon()
		});
	});

	async function retry() {
		store.loading = true;
		await store.load();
	}
</script>

<div class="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
	<h1 class={PAGE_H1} tabindex="-1">{m.workers_title()}</h1>
	{#if allowed}
		<Button variant="primary" onclick={() => (adding = true)} data-testid="workers-add"
			>{m.workers_add()}</Button
		>
	{/if}
</div>
<p class="mt-2 text-muted-text">{PURPOSE()}</p>

<section class="mt-6 flex flex-col gap-4" aria-label={m.workers_list()}>
	<!-- Present from the start, so a failing port is announced when it appears. -->
	<p role="status" data-testid="workers-start-failure" class={startFailing ? '' : 'sr-only'}>
		{startFailing}
	</p>

	{#if store.loading && list === null}
		<p class="sr-only" role="status">{m.workers_loading()}</p>
		<Skeleton class="h-12 w-full" />
	{:else if list === null}
		<Banner kind="error">
			{m.workers_load_failed()}
			{#snippet action()}<Button dense loading={store.loading} onclick={retry}
					>{m.workers_retry()}</Button
				>{/snippet}
		</Banner>
	{:else}
		{#if store.loadFailed}<Banner kind="warning">{m.workers_stale()}</Banner>{/if}
		{#if !allowed && !list.start_failure}
			<div data-testid="workers-off">
				<Banner kind="info" title={m.workers_off_title()}>
					{workers.length > 0 ? `${m.workers_off()} ${m.workers_off_joined()}` : m.workers_off()}
				</Banner>
			</div>
		{/if}

		{#if workers.length === 0}
			{#if allowed}
				<EmptyState
					class="x-large:px-0"
					title={m.workers_empty_title()}
					text={m.workers_empty()}
					headingLevel={2}
				>
					{#snippet action()}
						<Button onclick={() => (adding = true)}>{m.workers_add()}</Button>
					{/snippet}
				</EmptyState>
			{/if}
		{:else}
			{#if wide}
				<table class="w-full text-start text-small" data-testid="workers-table">
					<caption class="sr-only">{m.workers_list()}</caption>
					<thead>
						<tr class="border-b border-field-border text-muted-text">
							<th scope="col" class="py-2 pe-3 text-start font-medium">{m.workers_col_status()}</th>
							<th scope="col" class="py-2 pe-3 text-start font-medium">{m.workers_col_name()}</th>
							<th scope="col" class="py-2 pe-3 text-start font-medium">{m.workers_col_ips()}</th>
							<th scope="col" class="py-2 pe-3 text-end font-medium">{m.workers_col_rate()}</th>
							<th scope="col" class="py-2 pe-3 text-end font-medium">{m.workers_col_spool()}</th>
							<th scope="col" class="py-2 text-end font-medium">{m.workers_col_leases()}</th>
						</tr>
					</thead>
					<tbody>
						{#each workers as w (w.id)}
							<tr class="border-b border-field-border" data-worker={w.id}>
								<td class="py-2 pe-3"><StatusLabel worker={w} /></td>
								<th scope="row" class="py-2 pe-3 text-start font-normal">
									<button
										type="button"
										class="{FOCUS_RING} text-start text-primary underline wrap-anywhere"
										aria-haspopup="dialog"
										onclick={() => show(w)}>{nameOf(w)}</button
									>
								</th>
								<td class="py-2 pe-3 font-mono text-caption break-all">
									{#if w.external_ips.length > 0}{w.external_ips.join(', ')}{:else}<span
											class="font-sans text-small">{DASH}</span
										>{/if}
								</td>
								<td class="py-2 pe-3 text-end tabular-nums" data-testid="worker-rate">{rate(w)}</td>
								<td class="py-2 pe-3 text-end tabular-nums" data-testid="worker-spool"
									>{formatBytes(w.spool_bytes, locale)}</td
								>
								<td class="py-2 text-end tabular-nums" data-testid="worker-leases"
									>{formatCount(w.leases, locale)}</td
								>
							</tr>
						{/each}
					</tbody>
				</table>
			{:else}
				<ul class="flex flex-col gap-2" data-testid="workers-cards">
					{#each workers as w (w.id)}
						<li class="rounded-box border border-field-border" data-worker={w.id}>
							<button
								type="button"
								class="{FOCUS_RING} flex w-full flex-col items-start gap-1 p-3 text-start"
								aria-haspopup="dialog"
								onclick={() => show(w)}
							>
								<span class="font-medium text-primary underline wrap-anywhere">{nameOf(w)}</span>
								<StatusLabel worker={w} />
								<span class="text-small text-muted-text"
									>{m.workers_card_rate({ rate: rate(w) })}</span
								>
							</button>
						</li>
					{/each}
				</ul>
			{/if}
		{/if}
	{/if}
</section>

{#if selected}
	{#await opened(import('./WorkerDrawer.svelte'), () => (openId = null)) then WorkerDrawer}
		<WorkerDrawer
			bind:open={drawerOpen}
			{store}
			worker={selected}
			rates={store.rates.get(selected.id)}
			{allowed}
			{gone}
		/>
	{/await}
{/if}
{#if adding}
	{#await opened(import('./AddWorkerDialog.svelte'), () => (adding = false)) then AddWorkerDialog}
		<AddWorkerDialog bind:open={adding} {store} />
	{/await}
{/if}
