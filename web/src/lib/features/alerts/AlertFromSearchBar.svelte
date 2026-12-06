<script lang="ts">
	// "Create alert from this search" (U18): Search shows this bar when the Alerts page sends you
	// here (`?create-alert=1`). It shows the query and how many torrents match now, and opens the
	// Create alert dialog with that query. The page imports it only when the parameter is present.
	import { formatCompact, formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import { toast } from '$lib/ui/feedback/toasts.svelte';
	import { DEFAULT_SORT, search } from '$lib/state/search.svelte';
	import { results } from '../search/results/results.svelte';

	let Dialog = $state<typeof import('./SaveSearchDialog.svelte').default>();
	let open = $state(false);
	let loading = $state(false);
	const q = $derived(search.q.trim());

	const matches = $derived.by(() => {
		if (q === '' || results.status !== 'ready') return '';
		const n = results.hits.length === 0 ? 0 : results.total;
		const locale = currentLocale();
		if (n === 0) return m.alerts_bar_matches_zero();
		if (results.totalApprox)
			return m.alerts_bar_matches_approx({ count: formatCompact(n, locale) });
		return n === 1
			? m.alerts_bar_matches_one()
			: m.alerts_bar_matches({ count: formatCount(n, locale) });
	});

	async function create() {
		loading = true;
		try {
			// The toolbar's loader: the dialog's preload list stays out of this chunk.
			Dialog ??= (await (await import('../search/toolbar/save-dialog')).load()).default;
			open = true;
		} catch {
			toast.push({ kind: 'error', text: m.alerts_error_load() });
		} finally {
			loading = false;
		}
	}
</script>

<section
	class="mb-4 flex flex-wrap items-center gap-4 rounded-box border border-base-300 bg-base-100 p-4"
	aria-labelledby="alert-bar-title"
	data-testid="alert-from-search"
>
	<div class="flex min-w-0 flex-1 flex-col gap-1">
		<h2 id="alert-bar-title" class="font-semibold">{m.alerts_bar_title()}</h2>
		{#if q === ''}
			<p class="text-small" data-testid="alert-bar-empty">{m.alerts_bar_empty()}</p>
		{:else}
			<p class="text-small"><Mono wrap>{q}</Mono></p>
			<p class="text-small" data-testid="alert-bar-matches">{matches}</p>
		{/if}
	</div>
	<Button variant="primary" disabled={q === ''} {loading} onclick={() => void create()}>
		{m.alerts_new()}
	</Button>
</section>
{#if Dialog}
	<Dialog
		bind:open
		q={search.q}
		sort={search.sort === DEFAULT_SORT ? null : search.sort}
		onSaved={() => {}}
	/>
{/if}
