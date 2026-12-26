<script lang="ts">
	// One worker's drawer (§19.7; review 02 §5.7): the facts the list leaves out, then what you can
	// do. Pause, Drain and Resume are plain buttons (reversible); Quarantine asks once in a line,
	// because undoing it needs the password; Revoke and Purge sit in the Danger zone (§10.10.7).
	// Loaded when a worker is first opened. Every value is the server's; a refused action leaves the
	// worker as it was and says why.
	import { tick } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Sheet from '$lib/ui/overlays/Sheet.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import {
		DASH,
		formatBytes,
		formatCompact,
		formatCount,
		formatPercent,
		formatSpan
	} from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import BudgetForm from './BudgetForm.svelte';
	import StatusLabel from './StatusLabel.svelte';
	import RelativeTime from '$lib/ui/labels/RelativeTime.svelte';
	import { opened } from '$lib/ui/part/opened';
	import { actions as actionsOf, type Rates, type Worker } from './logic';
	import type { WorkersStore } from './store.svelte';
	import { failureWords } from './words';

	interface Props {
		open: boolean;
		store: WorkersStore;
		worker: Worker;
		rates: Rates | undefined;
		/** Workers are on: actions are offered. Off, every action is refused, so none is shown. */
		allowed: boolean;
		/** It left the list (revoked or purged): its last values stay, with nothing to act on. */
		gone?: boolean;
	}
	let { open = $bindable(), store, worker: w, rates, allowed, gone = false }: Props = $props();

	const uid = $props.id();
	const locale = $derived(currentLocale());
	const name = $derived(w.name ?? m.workers_unnamed({ id: String(w.id) }));
	const can = $derived(actionsOf(w));

	const count = (n: number) => formatCount(n, locale);
	const perMinute = (v: number | null | undefined) =>
		v === null || v === undefined ? DASH : formatCompact(v, locale);
	function clock(ms: number | null): string {
		if (ms === null) return DASH;
		if (Math.abs(ms) < 1000) return m.workers_clock_in_step();
		const span = formatSpan(Math.abs(ms) / 1000, locale);
		return ms > 0 ? m.workers_clock_ahead({ span }) : m.workers_clock_behind({ span });
	}
	// A fact is a value, or a moment shown with the app's own relative time (after any words).
	type Fact = { key: string; label: string; value: string; mono?: boolean; at?: number | null };
	const quarantine = $derived.by((): Fact | null => {
		const q = w.quarantine;
		if (!q) return null;
		const label = m.workers_fact_quarantine();
		const value = {
			admin: m.workers_quarantine_admin,
			reverify_failed: m.workers_quarantine_reverify,
			unreadable: m.workers_quarantine_unreadable
		}[q.reason]();
		return { key: 'quarantine', label, value, at: q.since ?? undefined };
	});
	const facts = $derived<Fact[]>([
		{
			key: 'ips',
			label: m.workers_fact_ips(),
			value: w.external_ips.join(', ') || DASH,
			mono: true
		},
		{ key: 'claimed', label: m.workers_fact_claimed(), value: perMinute(rates?.claimed) },
		{ key: 'fetched', label: m.workers_fact_fetched(), value: perMinute(rates?.fetched) },
		{ key: 'processed', label: m.workers_fact_processed(), value: perMinute(rates?.processed) },
		{
			key: 'cpu',
			label: m.workers_fact_cpu(),
			value: w.cpu_permille === null ? DASH : formatPercent(w.cpu_permille / 1000, locale, 0)
		},
		{
			key: 'ram',
			label: m.workers_fact_ram(),
			value: w.rss_mb === null ? DASH : formatBytes(w.rss_mb * 1024 * 1024, locale)
		},
		{ key: 'spool', label: m.workers_fact_spool(), value: formatBytes(w.spool_bytes, locale) },
		{ key: 'clock', label: m.workers_fact_clock(), value: clock(w.clock_offset_ms) },
		{ key: 'leases', label: m.workers_fact_leases(), value: formatCompact(w.leases, locale) },
		{ key: 'seen', label: m.workers_fact_seen(), value: '', at: w.last_seen_at },
		...(quarantine ? [quarantine] : [])
	]);

	let busy = $state<string | null>(null);
	let problem = $state('');
	async function run(key: string, step: () => Promise<unknown>) {
		if (busy) return;
		busy = key;
		problem = '';
		try {
			await step();
		} catch (e) {
			problem = failureWords(e, name);
		} finally {
			busy = null;
		}
	}

	// An action swaps its button for another (Pause for Resume): focus moves to the one that took its
	// place, or to the first action left, or to the heading when none is.
	async function focusAction(...ids: string[]) {
		await tick();
		for (const id of ids) {
			const el = document.getElementById(`${uid}-${id}`);
			if (el) return el.focus();
		}
		const row = document.getElementById(`${uid}-actions-row`);
		(
			row?.querySelector<HTMLElement>('button') ?? document.getElementById(`${uid}-actions`)
		)?.focus();
	}
	async function act(key: 'pause' | 'drain' | 'resume', step: () => Promise<unknown>) {
		await run(key, step);
		await focusAction(key, key === 'resume' ? 'pause' : 'resume');
	}

	// Quarantine asks once, in a line under the buttons; focus starts on Cancel.
	let asking = $state(false);
	async function askQuarantine() {
		asking = true;
		await tick();
		document.getElementById(`${uid}-q-cancel`)?.focus();
	}
	async function quarantineNow() {
		await run('quarantine', () => store.quarantine(w.id));
		asking = false;
		await focusAction('release', 'quarantine');
	}
	function cancelQuarantine() {
		asking = false;
		void tick().then(() => document.getElementById(`${uid}-quarantine`)?.focus());
	}

	let dialog = $state<'release' | 'revoke' | 'purge' | null>(null);
	// Each dialog stays mounted while open; `dialogOpen` follows its own close.
	let dialogOpen = $state(false);
	function openDialog(d: 'release' | 'revoke' | 'purge') {
		dialog = d;
		dialogOpen = true;
	}
	$effect(() => {
		if (dialogOpen) return;
		// Release replaces its own button, so focus has nowhere to go back to.
		if (dialog === 'release' && !document.getElementById(`${uid}-release`))
			void focusAction('quarantine');
		dialog = null;
	});
	// A worker that changed state while asking (another tab, the worker itself) drops the question.
	$effect(() => {
		if (!can.quarantine) asking = false;
	});
</script>

<Sheet bind:open title={name} closeLabel={m.workers_close()} side="right">
	<div class="flex flex-col gap-6" data-testid="worker-drawer" data-worker={w.id}>
		<div class="flex flex-col gap-2">
			{#if gone}<Banner kind="info">{m.workers_error_unknown()}</Banner>{/if}
			<StatusLabel worker={w} />
			{#if w.status === 'quarantined'}
				<p class="text-small text-muted-text">{m.workers_quarantined_help()}</p>
			{:else if w.status === 'offline' && w.drained}
				<p class="text-small text-muted-text">{m.workers_drained_help()}</p>
			{:else if w.status === 'offline'}
				<p class="text-small text-muted-text">{m.workers_offline_help()}</p>
			{:else if w.vpn_down}
				<p class="text-small text-muted-text">{m.workers_vpn_down_help()}</p>
			{/if}
			{#if w.clock_skewed && w.status !== 'offline'}
				<Banner kind="warning">{m.workers_skew_help()}</Banner>
			{/if}
		</div>

		<section aria-labelledby="{uid}-facts" class="flex flex-col gap-2">
			<h2 id="{uid}-facts" class="text-small font-semibold">{m.workers_facts()}</h2>
			<dl class="grid grid-cols-1 gap-x-4 gap-y-1 text-small large:grid-cols-2">
				{#each facts as f (f.key)}
					<dt class="text-muted-text">{f.label}</dt>
					<dd
						class="tabular-nums wrap-anywhere {f.mono ? 'font-mono text-caption' : ''}"
						data-fact={f.key}
					>
						{f.value}{#if f.at !== undefined}<RelativeTime
								seconds={f.at}
								class={f.value ? 'block' : ''}
							/>{/if}
					</dd>
				{/each}
			</dl>
		</section>

		{#if allowed && !gone}
			<section aria-labelledby="{uid}-actions" class="flex flex-col gap-2">
				<h2 id="{uid}-actions" tabindex="-1" class="text-small font-semibold">
					{m.workers_actions()}
				</h2>
				<p class="text-small text-muted-text">{m.workers_actions_help()}</p>
				<div id="{uid}-actions-row" class="flex flex-wrap gap-2">
					{#if can.pause}
						<Button
							id="{uid}-pause"
							dense
							loading={busy === 'pause'}
							onclick={() => act('pause', () => store.pause(w.id))}>{m.workers_pause()}</Button
						>
					{/if}
					{#if can.drain}
						<Button
							id="{uid}-drain"
							dense
							loading={busy === 'drain'}
							onclick={() => act('drain', () => store.drain(w.id))}>{m.workers_drain()}</Button
						>
					{/if}
					{#if can.resume}
						<Button
							id="{uid}-resume"
							dense
							loading={busy === 'resume'}
							onclick={() => act('resume', () => store.resume(w.id))}>{m.workers_resume()}</Button
						>
					{/if}
					{#if can.quarantine}
						<Button
							id="{uid}-quarantine"
							dense
							aria-expanded={asking}
							onclick={askQuarantine}
							disabled={asking}>{m.workers_quarantine()}</Button
						>
					{/if}
					{#if can.release}
						<Button id="{uid}-release" dense onclick={() => openDialog('release')}
							>{m.workers_release()}…</Button
						>
					{/if}
				</div>
				{#if asking}
					<div
						role="group"
						aria-labelledby="{uid}-q-text"
						class="flex flex-col gap-2 rounded-box border border-field-border p-3"
						data-testid="worker-quarantine-ask"
					>
						<p id="{uid}-q-text">{m.workers_quarantine_ask({ name })}</p>
						<div class="flex flex-wrap gap-2">
							<Button id="{uid}-q-cancel" dense onclick={cancelQuarantine}
								>{m.workers_cancel()}</Button
							>
							<Button
								dense
								variant="danger"
								loading={busy === 'quarantine'}
								onclick={quarantineNow}
								data-testid="worker-quarantine-confirm">{m.workers_quarantine()}</Button
							>
						</div>
					</div>
				{/if}
				<div aria-live="polite">
					{#if problem}<Banner kind="error" live={false}>{problem}</Banner>{/if}
				</div>
			</section>

			<BudgetForm {store} worker={w} />

			<section
				aria-labelledby="{uid}-danger"
				class="flex flex-col gap-3 rounded-box border border-error p-3"
				data-testid="worker-danger"
			>
				<h2 id="{uid}-danger" class="text-small font-semibold">{m.workers_danger()}</h2>
				<div class="flex flex-col gap-1">
					<div>
						<Button dense variant="danger" onclick={() => openDialog('revoke')}
							>{m.workers_revoke()}…</Button
						>
					</div>
					<p class="text-small text-muted-text">{m.workers_revoke_help()}</p>
				</div>
				<div class="flex flex-col gap-1">
					<div>
						<Button dense variant="danger" onclick={() => openDialog('purge')}
							>{m.workers_purge()}…</Button
						>
					</div>
					<p class="text-small text-muted-text">{m.workers_purge_help()}</p>
				</div>
			</section>
		{/if}
	</div>
</Sheet>

{#if dialog === 'release'}
	{#await opened(import('./ReleaseDialog.svelte'), () => (dialog = null)) then ReleaseDialog}
		<ReleaseDialog bind:open={dialogOpen} {store} worker={w} {name} />
	{/await}
{:else if dialog === 'revoke'}
	{#await opened(import('./RevokeDialog.svelte'), () => (dialog = null)) then RevokeDialog}
		<RevokeDialog bind:open={dialogOpen} {store} worker={w} {name} {count} />
	{/await}
{:else if dialog === 'purge'}
	{#await opened(import('./PurgeDialog.svelte'), () => (dialog = null)) then PurgeDialog}
		<PurgeDialog bind:open={dialogOpen} {store} worker={w} {name} {count} />
	{/await}
{/if}
