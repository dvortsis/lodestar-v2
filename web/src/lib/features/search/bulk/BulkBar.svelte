<script lang="ts">
	// The bulk bar (§10.4): Copy magnets, Export and Compare (2–5) for the selected rows. Each reports
	// through a toast; the count is announced by the panel's polite region. Send waits for an API to
	// send to (docs/decisions/2026-10-31-S-search-5.md). Loaded when the first row is selected.
	import { tick } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Icon from '$lib/kit/Icon.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import { toast } from '$lib/ui/feedback/toasts.svelte';
	import { compareHref } from '$lib/features/compare/href';
	import {
		COMPARE_MAX,
		COMPARE_MIN,
		EXPORT_MAX,
		canCompare,
		copyMagnets,
		download,
		exportHashes
	} from './actions';
	import './bulk.css';
	import { selection } from './selection.svelte';

	const id = $props.id();
	const locale = $derived(currentLocale());
	const n = $derived(selection.count);
	let manual = $state<string | null>(null);
	let manualEl = $state<HTMLTextAreaElement>();
	let busy = $state<'copy' | 'export' | null>(null);

	// A manual copy box holds the selection it was opened for. When the selection changes it closes
	// (never shows stale magnets); focus returns to Copy if it was inside, so a keyboard user can
	// copy again.
	let bar = $state<HTMLElement>();
	let shownFor: string[] = [];
	$effect(() => {
		if (manual === null || selection.hashes === shownFor) return;
		const inside = manualEl?.parentElement?.contains(document.activeElement);
		manual = null;
		if (inside) bar?.querySelector<HTMLElement>('[data-testid="bulk-copy"]')?.focus();
	});

	async function copy() {
		busy = 'copy';
		const r = await copyMagnets(selection.hashes);
		busy = null;
		if (!r.ok)
			toast.push({
				kind: 'error',
				text:
					r.reason === 'too_many'
						? m.search_bulk_too_many({ max: formatCount(EXPORT_MAX, locale) })
						: m.search_bulk_failed()
			});
		else if (!r.copied) {
			// The clipboard refused (a slow answer ends the click's permission): show every magnet,
			// one per line, selected, for Ctrl+C. (Detail's manual field is a single line.)
			manual = r.text;
			shownFor = selection.hashes;
			void tick().then(() => {
				manualEl?.focus();
				manualEl?.select();
			});
		} else
			toast.push({
				kind: 'success',
				text: (r.count === 1 ? m.search_bulk_copied_one : m.search_bulk_copied_other)({
					count: formatCount(r.count, locale)
				})
			});
	}

	async function exportFile() {
		busy = 'export';
		const r = await exportHashes(selection.hashes, 'csv');
		busy = null;
		if (!r.ok)
			return void toast.push({
				kind: 'error',
				text:
					r.reason === 'too_many'
						? m.search_bulk_too_many({ max: formatCount(EXPORT_MAX, locale) })
						: m.search_bulk_failed()
			});
		download(r.text, r.filename, 'text/csv');
		toast.push({
			kind: 'success',
			text: m.search_bulk_exported()
		});
	}

	function compare() {
		const density = page.url.searchParams.get('density');
		const href = compareHref(selection.hashes, new URLSearchParams(density ? { density } : {}));
		// eslint-disable-next-line svelte/no-navigation-without-resolve -- compareHref() resolves
		void goto(href);
	}
</script>

<section
	bind:this={bar}
	class="bulk-bar bb"
	aria-label={m.search_bulk_label()}
	data-testid="bulk-bar"
>
	<button
		type="button"
		class="icon-button"
		aria-label={m.search_bulk_clear()}
		title={m.search_bulk_clear()}
		onclick={() => (selection.mode = false)}
		data-testid="bulk-clear"><Icon name="close" size={16} /></button
	>
	<strong class="bulk-count" data-testid="bulk-count">
		{(n === 1 ? m.search_bulk_count_one : m.search_bulk_count_other)({
			count: formatCount(n, locale)
		})}
	</strong>
	<button
		type="button"
		class="primary-btn"
		disabled={busy === 'copy'}
		onclick={() => void copy()}
		data-testid="bulk-copy">{m.search_bulk_copy()}</button
	>
	<button
		type="button"
		disabled={busy === 'export'}
		onclick={() => void exportFile()}
		data-testid="bulk-export"><Icon name="download" size={16} />{m.search_bulk_export()}</button
	>
	<!-- Off says why (kit, behavior.md). -->
	<button
		type="button"
		disabled={!canCompare(n)}
		aria-describedby={canCompare(n) ? undefined : `${id}-hint`}
		onclick={compare}
		data-testid="bulk-compare">{m.search_bulk_compare()}</button
	>
	{#if !canCompare(n)}
		<span class="muted" id="{id}-hint" data-testid="bulk-compare-hint">
			{m.search_bulk_compare_hint({ min: COMPARE_MIN, max: COMPARE_MAX })}
		</span>
	{/if}
	{#if manual !== null}
		<div class="bb-manual" data-testid="bulk-manual">
			<label for="{id}-manual">{m.search_bulk_manual_label()}</label>
			<textarea
				id="{id}-manual"
				bind:this={manualEl}
				readonly
				rows="4"
				value={manual}
				data-testid="bulk-manual-text"></textarea>
			<Button dense variant="quiet" onclick={() => (manual = null)} data-testid="bulk-manual-close"
				>{m.search_bulk_manual_close()}</Button
			>
		</div>
	{/if}
</section>
