<script lang="ts">
	// What marking a torrent as abuse also refuses: how many files with what total size, and how
	// many stored torrents share it. The count is asked for here, so the dialog never waits for it;
	// "Not known" when the server can't say.
	import { onDestroy } from 'svelte';
	import { api } from '$lib/api/client';
	import type { components } from '$lib/api/schema';
	import { formatBytes, formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';

	let { sizes, hash }: { sizes: components['schemas']['BlocksSizes']; hash: string } = $props();

	const ctl = new AbortController();
	onDestroy(() => ctl.abort());
	const count = (n: number | null | undefined) =>
		n == null ? m.filters_confirm_unknown() : formatCount(n, currentLocale());
	/** Undefined while it's asked, null when it isn't known. */
	let stored = $state<number | null>();
	$effect(() => {
		if (!hash) {
			stored = null;
			return;
		}
		stored = undefined;
		const asked = hash;
		api
			.get('/filters/same-sizes', { query: { hash }, signal: ctl.signal })
			.then((r) => r.stored)
			.catch(() => null)
			.then((n) => {
				if (asked === hash) stored = n;
			});
	});
</script>

<dl class="flex flex-col gap-1" data-testid="same-sizes">
	<div class="flex justify-between gap-3">
		<dt class="text-muted-text">{m.filters_confirm_files()}</dt>
		<dd class="tabular-nums" data-testid="same-sizes-files">{count(sizes.files)}</dd>
	</div>
	<div class="flex justify-between gap-3">
		<dt class="text-muted-text">{m.filters_confirm_size()}</dt>
		<dd class="tabular-nums" data-testid="same-sizes-bytes">
			{sizes.bytes === null
				? m.filters_confirm_unknown()
				: formatBytes(sizes.bytes, currentLocale())}
		</dd>
	</div>
	<div class="flex justify-between gap-3">
		<dt class="text-muted-text">{m.filters_confirm_stored()}</dt>
		<dd class="tabular-nums" aria-live="polite" data-testid="same-sizes-stored">
			{stored === undefined ? m.filters_confirm_checking() : count(stored)}
		</dd>
	</div>
</dl>
