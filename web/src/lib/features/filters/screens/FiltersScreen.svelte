<script lang="ts">
	// Settings → Filters & Safety (§20.7): switches, your rules, exceptions and the review queue.
	// Every change goes through the flows' dialog (preview, warning, password). The screen only
	// shows what the server last said; it decides nothing about a change.
	import { onDestroy, onMount, type Component } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { PAGE_H1 } from '$lib/ui/layout/classes';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Skeleton from '$lib/ui/feedback/Skeleton.svelte';
	import { undoChange } from './ops';
	import { createModel } from './model.svelte';
	import { loadNames } from './names.svelte';
	import Switches from './Switches.svelte';
	import Rules from './Rules.svelte';

	const model = createModel();
	let Dialog = $state<Component<Record<string, unknown>>>();
	let dialogFailed = $state(false);

	// The dialog loads on the first change, not with the screen.
	async function ensureDialog() {
		if (Dialog) return true;
		try {
			Dialog = (await (await import('../flows-door')).load()).ChangeDialog as never;
			return true;
		} catch {
			dialogFailed = true;
			return false;
		}
	}
	const ask: typeof model.start = async (change, p) => {
		dialogFailed = false;
		try {
			if (await ensureDialog()) await model.start(change, p);
		} catch {
			dialogFailed = true;
		}
	};

	let heading = $state<HTMLElement>();
	// A change can remove the row whose button opened the dialog; focus then goes where the change
	// says, or to the page's top, rather than to <body> (§10.13).
	// It's lost once it's nowhere for two frames: the closing dialog can hold it while it leaves the
	// page, and then puts it back itself where it can.
	function keepFocus() {
		let frames = 0;
		let lost = 0;
		const look = () => {
			const now = document.activeElement;
			lost = !now || now === document.body ? lost + 1 : 0;
			if (lost > 1) (model.pending.back?.() ?? heading)?.focus();
			else if ((lost || now?.closest('[role="dialog"]')) && frames++ < 60)
				requestAnimationFrame(look);
		};
		requestAnimationFrame(look);
	}

	// The rules' names load beside the first request, and the screen waits for them so a row doesn't
	// change from its code to its name under the reader; but only until they arrive, fail, or take
	// longer than NAMES_WAIT. A failed or slow load shows the codes (a late one then names them).
	const NAMES_WAIT = 1500;
	let named = $state(false);
	onMount(() => {
		void model.load();
		const done = () => (named = true);
		const late = setTimeout(done, NAMES_WAIT);
		void loadNames().then(() => {
			clearTimeout(late);
			done();
		});
		return () => clearTimeout(late);
	});
	onDestroy(model.destroy);
</script>

<h1 class={PAGE_H1} tabindex="-1" bind:this={heading}>{m.filters_title()}</h1>
<p class="text-muted-text">{m.filters_purpose()}</p>

{#if dialogFailed}
	<div data-testid="filters-dialog-failed">
		<Banner kind="error">{m.filters_dialog_failed()}</Banner>
	</div>
{/if}

{#if model.overview && model.failed}
	<div data-testid="filters-stale">
		<Banner kind="warning">
			{m.filters_stale()}
			{#snippet action()}
				<Button onclick={model.load} data-testid="filters-reload">{m.filters_retry()}</Button>
			{/snippet}
		</Banner>
	</div>
{/if}

{#if model.overview && named}
	{@const o = model.overview}
	<div class="flex flex-col gap-8" data-testid="filters-screen">
		{#if o.pack_conditions?.length || o.packs_seeded_over_rules != null}
			<!-- Loaded only when the server reports a pack condition, so the first view's size holds. -->
			{#await import('./PackConditions.svelte') then C}<C.default {o} />{:catch}<Banner kind="error"
					>{m.filters_part_failed()}</Banner
				>{/await}
		{/if}
		<Switches {o} {ask} />
		<Rules {o} {ask} reload={model.load} />
		<section class="flex flex-col gap-3" aria-labelledby="filters-undo-h">
			<h2 id="filters-undo-h" class="text-body-lg font-semibold">{m.filters_undo_heading()}</h2>
			<p class="text-muted-text">{m.filters_undo_help()}</p>
			<div>
				<Button
					onclick={() => ask(undoChange(), { title: m.filters_undo_title() })}
					data-testid="filters-undo">{m.filters_undo()}</Button
				>
			</div>
		</section>
		{#await import('./Queue.svelte') then { default: Queue }}
			<Queue {model} {ask} />
		{:catch}
			<Banner kind="error">{m.filters_part_failed()}</Banner>
		{/await}
	</div>
{:else if model.failed}
	<div data-testid="filters-failed">
		<Banner kind="error">
			{m.filters_load_failed()}
			{#snippet action()}
				<Button onclick={model.load} data-testid="filters-retry">{m.filters_retry()}</Button>
			{/snippet}
		</Banner>
	</div>
{:else}
	<p role="status" class="sr-only">{m.filters_loading()}</p>
	<Skeleton lines={6} />
{/if}

{#if Dialog && model.flow}
	<Dialog
		flow={model.flow}
		title={model.pending.title}
		description={model.pending.description}
		danger={model.pending.danger}
		applyLabel={model.pending.applyLabel}
		shadowDays={model.pending.shadowDays}
		onapplied={model.load}
		onclose={keepFocus}
	/>
{/if}
