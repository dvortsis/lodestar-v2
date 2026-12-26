<script lang="ts">
	// The bitmagnet export (OUT-0): what's always left out, export's own adult setting
	// (`AdultSwitch.svelte`), and the download with its progress. The browser saves the
	// file as it streams; the screen finds the export's job in `/jobs` (a download's response
	// headers aren't readable) and shows the server's counts, including a cap that cut it short:
	// the file has no trailer, so this is the only place that says so.
	import { ticketed } from '$lib/api/download';
	import { onDestroy, onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { api } from '$lib/api/client';
	import { formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import { FOCUS_RING, TARGET_MIN } from '$lib/ui/classes';
	import IconWarning from '~icons/ph/warning-bold';
	import AdultSwitch from './AdultSwitch.svelte';
	import { EXPORT_URL, exportView, keepPolling, lastExportId, ourExport, type Job } from './logic';

	const POLL_MS = 1000;

	// The export: when it was started (Unix seconds), and its job once found.
	let clickedAt = $state<number | null>(null);
	let job = $state.raw<Job | null>(null);
	/**
	 * The highest export job id seen so far (`lastExportId`): from the read when the screen opens,
	 * then every job a press found. Null until a read answers. A press matches its job by an id
	 * above it, so the browser's and the server's clocks never have to agree.
	 */
	let seen: number | null = null;
	/** Whether a read has set `seen` (shown on the link, so tests can wait for it). */
	let idsKnown = $state(false);
	// No job was ever found (`lost`), or one was and `/jobs` stopped answering (`stale`).
	let lost = $state(false);
	let stale = $state(false);
	/** Failed `/jobs` reads in a row; a few are retried before saying the progress is lost. */
	let misses = 0;
	const MISSES = 3;
	let timer: ReturnType<typeof setTimeout> | undefined;
	/** Which press the polling belongs to: a newer one ends the older one's chain. */
	let press = 0;
	let live = true;

	const n = (v: number | null) => formatCount(v, currentLocale());
	const view = $derived(exportView(job));

	/**
	 * One poll for press `mine`, whose job has an id above `after`, or (with `after` null) started
	 * within the fallback's slack of the click: the press came before any read answered, or the
	 * server restarted and its ids began again.
	 */
	function poll(mine: number, after: number | null) {
		if (!live || clickedAt === null || mine !== press) return;
		const since = clickedAt;
		api.get('/jobs').then(
			(r) => {
				if (!live || mine !== press) return;
				misses = 0;
				stale = false;
				lost = false;
				// Every listed export id below the press's: the server restarted and its ids began again,
				// so ids can't tell old from new any more.
				// An empty list (old jobs expired, the new one not listed yet) is no restart.
				const top = lastExportId(r.jobs);
				if (after !== null && top > 0 && top < after) after = null;
				job = ourExport(r.jobs, after, since) ?? job;
				// A job once found is never a later press's.
				if (job) seen = Math.max(seen ?? 0, job.id);
				const waited = Date.now() / 1000 - since;
				if (keepPolling(job, waited)) timer = setTimeout(() => poll(mine, after), POLL_MS);
				else if (!job) lost = true;
			},
			() => {
				if (!live || mine !== press) return;
				if (++misses < MISSES) timer = setTimeout(() => poll(mine, after), POLL_MS);
				// A job already found keeps its last state; only a never-found one is lost.
				else if (job) stale = true;
				else lost = true;
			}
		);
	}

	function started() {
		// The link's own click starts the download; this only watches it.
		clearTimeout(timer);
		job = null;
		lost = false;
		stale = false;
		misses = 0;
		clickedAt = Math.floor(Date.now() / 1000);
		const mine = ++press;
		const after = seen;
		timer = setTimeout(() => poll(mine, after), POLL_MS / 2);
	}

	onMount(() => {
		// The ids already taken, so the next export's job is told apart without comparing clocks.
		// A press before this answers uses the clock fallback (`ourExport`).
		api.get('/jobs').then(
			(r) => {
				seen = Math.max(seen ?? 0, lastExportId(r.jobs));
				idsKnown = true;
			},
			() => {}
		);
	});
	onDestroy(() => {
		live = false;
		clearTimeout(timer);
	});
</script>

<div class="flex flex-col gap-4" data-testid="outputs-bitmagnet">
	<p class="text-muted-text">{m.settings_outputs_bitmagnet_intro()}</p>
	<p data-testid="outputs-bitmagnet-left-out">{m.settings_outputs_bitmagnet_left_out()}</p>

	<AdultSwitch
		field="export_adult"
		testid="outputs-adult"
		heading={m.settings_outputs_adult_heading()}
		help={m.settings_outputs_adult_help()}
		title={m.settings_outputs_adult_title()}
		body={m.settings_outputs_adult_body()}
	/>

	<div class="flex flex-col gap-2">
		<div>
			<!-- eslint-disable svelte/no-navigation-without-resolve -- an API download, not a page -->
			<a
				class="btn btn-primary {FOCUS_RING} {TARGET_MIN}"
				href={EXPORT_URL}
				download
				onclick={(e) => {
					started();
					void ticketed(e);
				}}
				data-ids-known={idsKnown}
				data-testid="outputs-bitmagnet-start">{m.settings_outputs_bitmagnet_start()}</a
			>
			<!-- eslint-enable svelte/no-navigation-without-resolve -->
		</div>
		<!-- Mounted from the start, so screen readers announce what it says once an export starts.
		     The banners after it announce themselves, so they sit outside it. -->
		<div role="status" class="flex flex-col gap-1" data-testid="outputs-bitmagnet-progress">
			{#if clickedAt === null}
				<!-- nothing yet -->
			{:else if lost}
				<p>
					{m.settings_outputs_bitmagnet_lost()}
					<a class="link ls-focus" href={resolve('/settings/[section]', { section: 'jobs' })}
						>{m.settings_outputs_bitmagnet_jobs()}</a
					>
				</p>
			{:else if view.state === 'waiting'}
				<p>{m.settings_outputs_bitmagnet_waiting()}</p>
			{:else if view.state === 'running'}
				<p data-testid="outputs-bitmagnet-count">
					{view.total === null
						? m.settings_outputs_bitmagnet_running_unknown({ done: n(view.done) })
						: view.approx
							? m.settings_outputs_bitmagnet_running_approx({
									done: n(view.done),
									total: n(view.total)
								})
							: m.settings_outputs_bitmagnet_running({
									done: n(view.done),
									total: n(view.total)
								})}
				</p>
			{:else if view.state === 'paused'}
				<p data-testid="outputs-bitmagnet-count">
					{m.settings_outputs_bitmagnet_paused({ done: n(view.done) })}
				</p>
			{:else if view.state === 'done'}
				<p data-testid="outputs-bitmagnet-count">
					{m.settings_outputs_bitmagnet_done({ done: n(view.done) })}
				</p>
				{#if view.skipped > 0}<p class="text-small" data-testid="outputs-bitmagnet-skipped">
						{m.settings_outputs_bitmagnet_skipped({ skipped: n(view.skipped) })}
					</p>{/if}
			{/if}
			{#if clickedAt !== null && !lost && view.state === 'done' && view.truncated}
				<!-- Inside the region, so it's announced; a status banner inserted with its text isn't. -->
				<p class="flex items-start gap-2" data-testid="outputs-bitmagnet-truncated">
					<IconWarning class="mt-0.5 size-5 shrink-0 text-warning" aria-hidden="true" />
					<span
						><span class="sr-only">{m.settings_outputs_bitmagnet_warning()}</span>
						{m.settings_outputs_bitmagnet_truncated({ cap: n(view.cap) })}</span
					>
				</p>
			{/if}
			{#if stale}
				<p data-testid="outputs-bitmagnet-stale">
					{m.settings_outputs_bitmagnet_stale()}
					<a class="link ls-focus" href={resolve('/settings/[section]', { section: 'jobs' })}
						>{m.settings_outputs_bitmagnet_jobs()}</a
					>
				</p>
			{/if}
		</div>
		{#if clickedAt !== null && !lost}
			{#if view.state === 'cancelled' || view.state === 'failed'}
				<Banner kind="error"
					><span data-testid="outputs-bitmagnet-count"
						>{view.state === 'cancelled'
							? m.settings_outputs_bitmagnet_cancelled({ done: n(view.done) })
							: m.settings_outputs_bitmagnet_failed({ done: n(view.done) })}</span
					></Banner
				>
			{/if}
		{/if}
	</div>

	<p class="text-small">{m.settings_outputs_bitmagnet_import()}</p>
	<!-- Wrapped, not scrolled: the whole command reads at every width, and copies as one line. -->
	<pre
		class="whitespace-pre-wrap break-words rounded-box bg-base-200 p-3 font-mono text-small"
		data-testid="outputs-bitmagnet-curl"><code
			>curl --data-binary @lodestar-export-YYYYMMDD-HHMMSS.bitmagnet.ndjson http://&lt;bitmagnet-host&gt;:3333/import</code
		></pre>
</div>
