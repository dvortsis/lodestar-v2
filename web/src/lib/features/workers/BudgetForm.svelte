<script lang="ts">
	// A worker's budget (§19.7): intensity, the DHT pin, the fetch pool and the four caps. The form
	// holds what you typed until you save or discard it; a new poll doesn't overwrite an edit. Only
	// what changed is sent, and the worker the server returns is what the form shows after.
	import { untrack } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import SegmentedControl from '$lib/ui/controls/SegmentedControl.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import { formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { draftOf, patchOf, type BudgetDraft, type Worker } from './logic';
	import type { WorkersStore } from './store.svelte';
	import { failureWords } from './words';

	interface Props {
		store: WorkersStore;
		worker: Worker;
	}
	let { store, worker: w }: Props = $props();

	const uid = $props.id();
	const locale = $derived(currentLocale());
	const name = $derived(w.name ?? m.workers_unnamed({ id: String(w.id) }));

	// The draft follows the worker until you type; switching to another worker starts afresh.
	let draft = $state<BudgetDraft>(untrack(() => draftOf(w)));
	let dirty = $state(false);
	let forId = untrack(() => w.id);
	$effect(() => {
		const next = draftOf(w);
		if (w.id !== forId) {
			forId = w.id;
			dirty = false;
		}
		if (!dirty) draft = next;
	});
	function edit() {
		dirty = true;
		saved = false;
	}

	let errors = $state<Partial<Record<keyof BudgetDraft, string>>>({});
	let problem = $state('');
	let saved = $state(false);
	let busy = $state(false);

	const range = (r: { min: number; max: number }) =>
		m.workers_range({ min: formatCount(r.min, locale), max: formatCount(r.max, locale) });

	async function save(e: Event) {
		e.preventDefault();
		if (busy) return;
		problem = '';
		saved = false;
		const out = patchOf(w, draft);
		if (out.errors) {
			errors = Object.fromEntries(
				Object.entries(out.errors).map(([k, r]) => [k, range(r)])
			) as typeof errors;
			return;
		}
		errors = {};
		if (out.patch === null) {
			dirty = false;
			return;
		}
		busy = true;
		try {
			await store.update(w.id, out.patch);
			dirty = false;
			saved = true;
		} catch (err) {
			problem = failureWords(err, name);
		} finally {
			busy = false;
		}
	}
	function discard() {
		errors = {};
		problem = '';
		saved = false;
		dirty = false;
		draft = draftOf(w);
	}

	const intensities = $derived([
		{ value: 'low', label: m.workers_intensity_low() },
		{ value: 'balanced', label: m.workers_intensity_balanced() },
		{ value: 'aggressive', label: m.workers_intensity_aggressive() }
	]);
	const dhtModes = $derived([
		{ value: 'auto', label: m.workers_dht_auto() },
		{ value: 'off', label: m.workers_dht_off() }
	]);
	const caps = $derived([
		{ key: 'cpu_permille', label: m.workers_cpu_cap(), help: m.workers_cpu_cap_help(), unit: '' },
		{ key: 'down_kbps', label: m.workers_down_cap(), help: '', unit: m.workers_kbps() },
		{ key: 'up_kbps', label: m.workers_up_cap(), help: '', unit: m.workers_kbps() },
		{ key: 'ram_mb', label: m.workers_ram_cap(), help: '', unit: m.workers_mb() }
	] as const);
</script>

<section aria-labelledby="{uid}-budget" class="flex flex-col gap-3" data-testid="worker-budget">
	<h2 id="{uid}-budget" class="text-small font-semibold">{m.workers_budget()}</h2>
	<p class="text-small text-muted-text">{m.workers_budget_help()}</p>
	<form class="flex flex-col gap-4" onsubmit={save} novalidate>
		<div class="flex flex-col gap-1">
			<span class="text-small font-medium">{m.workers_intensity()}</span>
			<SegmentedControl
				class="flex-wrap"
				options={intensities}
				bind:value={draft.intensity}
				label={m.workers_intensity()}
				onchange={edit}
			/>
		</div>
		<div class="flex flex-col gap-1">
			<span class="text-small font-medium">{m.workers_dht()}</span>
			<SegmentedControl
				options={dhtModes}
				bind:value={draft.dht}
				label={m.workers_dht()}
				onchange={edit}
			/>
			<p class="text-small text-muted-text">{m.workers_dht_help()}</p>
		</div>
		<Field label="{m.workers_pool()} ({m.workers_pool_unit()})" error={errors.pool_cap}>
			{#snippet children(c)}
				<Input
					{...c}
					inputmode="numeric"
					bind:value={draft.pool_cap}
					oninput={edit}
					data-testid="budget-pool_cap"
				/>
			{/snippet}
		</Field>
		{#each caps as cap (cap.key)}
			<Field
				label={cap.unit ? `${cap.label} (${cap.unit})` : cap.label}
				help={cap.help || undefined}
				error={errors[cap.key]}
			>
				{#snippet children(c)}
					<Input
						{...c}
						inputmode="numeric"
						bind:value={draft[cap.key]}
						oninput={edit}
						data-testid="budget-{cap.key}"
					/>
				{/snippet}
			</Field>
		{/each}
		<div class="flex flex-wrap gap-2">
			<Button type="submit" variant="primary" dense loading={busy} data-testid="budget-save"
				>{m.workers_save()}</Button
			>
			<Button dense disabled={!dirty || busy} onclick={discard} data-testid="budget-discard"
				>{m.workers_discard()}</Button
			>
		</div>
		<div aria-live="polite" data-testid="budget-result">
			{#if problem}<Banner kind="error" live={false}>{problem}</Banner>
			{:else if saved}<p class="text-small">{m.workers_saved()}</p>{/if}
		</div>
	</form>
</section>
