<script lang="ts">
	// Purge a worker's data (§19.7, §10.10.7): says what goes, with the counts from
	// `GET /workers/{id}/purge/preview` (session only, no password), before the password is asked;
	// then shows the job's stages and its result. Focus starts on Cancel. Ticking "also delete
	// torrents no worker is recorded for" counts again, since that count reads the whole library.
	// The dialog never decides a purge went through: the job's own state does.
	import { onDestroy, tick, untrack } from 'svelte';
	import { api, ApiError, isAbort } from '$lib/api/client';
	import { m } from '$lib/paraglide/messages.js';
	import Dialog from '$lib/ui/overlays/Dialog.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import type { components } from '$lib/api/schema';
	import IconSpinner from '~icons/ph/circle-notch-bold';
	import type { PurgePreview, Worker } from './logic';
	import type { WorkersStore } from './store.svelte';
	import { failureWords, passwordWords } from './words';

	type Job = components['schemas']['BackgroundJob'];
	type Stage = components['schemas']['WorkerPurgeStage'];

	interface Props {
		open?: boolean;
		store: WorkersStore;
		worker: Worker;
		name: string;
		/** The locale's count formatter, from the drawer (so this chunk needs none of its own). */
		count: (n: number) => string;
	}
	let { open = $bindable(false), store, worker: w, name, count }: Props = $props();

	const uid = $props.id();
	const cancelId = `${uid}-cancel`;
	const formId = `${uid}-form`;
	const POLL_MS = 1000;
	const id = untrack(() => w.id);

	let password = $state('');
	let passwordError = $state('');
	let problem = $state('');
	let busy = $state(false);
	let unattributed = $state(false);
	let lost = $state(false);
	let job = $state.raw<Job | null>(null);
	let timer: ReturnType<typeof setTimeout> | undefined;
	let ctl: AbortController | undefined;
	let destroyed = false;

	let preview = $state.raw<PurgePreview | null>(null);
	let previewState = $state<'loading' | 'ready' | 'failed'>('loading');
	let previewCtl: AbortController | undefined;
	async function loadPreview() {
		previewCtl?.abort();
		const mine = (previewCtl = new AbortController());
		previewState = 'loading';
		preview = null;
		try {
			const p = await store.purgePreview(id, unattributed, mine.signal);
			if (mine.signal.aborted || destroyed) return;
			preview = p;
			previewState = 'ready';
		} catch (e) {
			if (isAbort(e) || destroyed) return;
			previewState = 'failed';
		}
	}
	$effect(() => {
		void unattributed;
		if (open && job === null) void untrack(loadPreview);
	});

	const running = $derived(
		job !== null && !lost && (job.state === 'running' || job.state === 'paused')
	);
	const stage = $derived<Stage>(job?.worker_purge?.stage ?? 'removing');
	const stageText = $derived(
		{
			removing: m.workers_purge_stage_removing,
			unattributed: m.workers_purge_stage_unattributed,
			finishing: m.workers_purge_stage_finishing,
			purged: m.workers_purge_stage_purged
		}[stage]()
	);
	// What goes: the worker's own torrents, plus the unattributed ones when ticked and counted.
	const total = $derived(
		preview
			? preview.stored.torrents + (unattributed ? (preview.unattributed?.torrents ?? 0) : 0)
			: 0
	);

	async function poll(jobId: number) {
		ctl = new AbortController();
		try {
			const next = await api.get('/jobs/{id}', { path: { id: jobId }, signal: ctl.signal });
			if (destroyed) return;
			job = next;
			if (next.state === 'running' || next.state === 'paused')
				timer = setTimeout(() => poll(jobId), POLL_MS);
			else void store.load();
		} catch (e) {
			if (destroyed || isAbort(e)) return;
			lost = true;
			void store.load();
		}
	}

	async function submit(e: Event) {
		e.preventDefault();
		if (busy) return;
		if (password === '') {
			passwordError = m.workers_password_needed();
			return;
		}
		passwordError = '';
		problem = '';
		busy = true;
		const typed = password;
		password = '';
		try {
			const started = await store.purge(id, typed, unattributed);
			job = started;
			if (started.state === 'running' || started.state === 'paused') void poll(started.id);
			else void store.load();
			// The form is gone; Close takes its place.
			await tick();
			if (!destroyed) document.getElementById(cancelId)?.focus();
		} catch (err) {
			const words = passwordWords(err);
			if (words) passwordError = words;
			else if (err instanceof ApiError && err.code === 'purge_running')
				problem = m.workers_purge_busy();
			else problem = failureWords(err, name);
		} finally {
			busy = false;
		}
	}

	$effect(() => {
		if (!open) password = '';
	});
	onDestroy(() => {
		destroyed = true;
		clearTimeout(timer);
		ctl?.abort();
		previewCtl?.abort();
		password = '';
	});
</script>

<Dialog
	bind:open
	title={m.workers_purge_title({ name })}
	closeLabel={m.workers_close()}
	initialFocus={() => document.getElementById(cancelId)}
>
	<!-- Present from the start, so a change to its content is announced. -->
	<div role="status" data-testid="worker-purge-status">
		{#if running}
			<p class="flex items-center gap-2">
				<IconSpinner class="size-5 shrink-0 motion-safe:animate-spin" aria-hidden="true" />
				{m.workers_purge_running({ name })}
			</p>
			<p class="ms-7" data-testid="worker-purge-stage">{stageText}</p>
		{/if}
	</div>
	{#if job === null}
		<form id={formId} class="flex flex-col gap-4" onsubmit={submit} autocomplete="off" novalidate>
			<p>{m.workers_purge_body({ name })}</p>
			<div data-testid="worker-purge-preview" aria-live="polite">
				{#if previewState === 'loading'}
					<p class="text-muted-text">{m.workers_purge_preview_loading()}</p>
				{:else if previewState === 'failed'}
					<Banner kind="warning" live={false}>
						{m.workers_purge_preview_failed()}
						{#snippet action()}<Button dense onclick={loadPreview}>{m.workers_retry()}</Button
							>{/snippet}
					</Banner>
				{:else if preview}
					<ul class="ms-5 flex list-disc flex-col gap-1">
						<li data-testid="preview-torrents">
							{m.workers_purge_torrents({ count: count(preview.stored.torrents) })}
						</li>
						{#if preview.stored.with_claims > 0}
							<li data-testid="preview-claims">
								{m.workers_purge_claims({ count: count(preview.stored.with_claims) })}
							</li>
						{/if}
						{#if preview.upgraded > 0}
							<li data-testid="preview-upgraded">
								{m.workers_purge_upgraded({ count: count(preview.upgraded) })}
							</li>
						{/if}
						{#if unattributed && preview.unattributed}
							<li data-testid="preview-unattributed">
								{m.workers_purge_unattributed_count({
									count: count(preview.unattributed.torrents)
								})}
							</li>
						{/if}
						<li>{m.workers_purge_insights()}</li>
					</ul>
				{/if}
			</div>
			<p class="font-semibold">{m.workers_purge_undo()}</p>
			<div class="flex flex-col gap-1">
				<Checkbox
					label={m.workers_purge_unattributed()}
					bind:checked={unattributed}
					aria-describedby="{uid}-unattributed-help"
					data-testid="worker-purge-unattributed"
				/>
				<p id="{uid}-unattributed-help" class="ms-7 text-small text-muted-text">
					{m.workers_purge_unattributed_help()}
				</p>
			</div>
			<Field
				label={m.workers_password()}
				help={m.workers_password_help()}
				error={passwordError}
				required
			>
				{#snippet children(c)}
					<Input
						{...c}
						type="password"
						bind:value={password}
						autocomplete="current-password"
						data-testid="worker-purge-password"
					/>
				{/snippet}
			</Field>
			{#if problem}<Banner kind="error">{problem}</Banner>{/if}
		</form>
	{:else}
		<div class="flex flex-col gap-3" data-testid="worker-purge-progress">
			{#if running}
				<p class="text-muted-text">{m.workers_purge_wait()}</p>
			{:else if lost}
				<Banner kind="warning">{m.workers_purge_lost()}</Banner>
			{:else if job.state === 'done'}
				<Banner kind="success">
					{m.workers_purge_done({
						name,
						count: count(
							(job.worker_purge?.torrents_deleted ?? 0) +
								(job.worker_purge?.unattributed_deleted ?? 0)
						)
					})}
				</Banner>
			{:else if job.state === 'cancelled'}
				<Banner kind="warning">{m.workers_purge_cancelled({ name })}</Banner>
			{:else}
				<Banner kind="error">{m.workers_purge_failed({ name })}</Banner>
			{/if}
		</div>
	{/if}
	{#snippet footer()}
		{#if job === null}
			<Button id={cancelId} onclick={() => (open = false)}>{m.workers_cancel()}</Button>
			<Button
				variant="danger"
				type="submit"
				form={formId}
				loading={busy}
				data-testid="worker-purge-confirm"
			>
				{#if previewState === 'ready' && total > 0}
					{total === 1
						? m.workers_purge_confirm_count_one({ name })
						: m.workers_purge_confirm_count({ count: count(total), name })}
				{:else}
					{m.workers_purge_confirm({ name })}
				{/if}
			</Button>
		{:else}
			<Button id={cancelId} onclick={() => (open = false)} data-testid="worker-purge-close"
				>{m.workers_close()}</Button
			>
		{/if}
	{/snippet}
</Dialog>
