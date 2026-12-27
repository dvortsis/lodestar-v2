<script lang="ts">
	// The first-run wizard's shell (§10.10.10): stepped progress, one primary action per step, Back
	// and Skip on the optional ones. The first steps (`SETUP_STEPS`) are done in /setup; the rest
	// load on demand, one chunk each, and share this frame. Progress sits in sessionStorage so a reload resumes, and
	// nothing else in the app waits on it.
	import { setContext, tick, type Component, type Snippet } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { formatCount } from '$lib/format';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import IconCheck from '~icons/ph/check-circle-bold';
	import IconSkip from '~icons/ph/skip-forward-bold';
	import IconHere from '~icons/ph/arrow-circle-right-bold';
	import IconLater from '~icons/ph/circle-bold';
	import {
		SETUP_STEPS,
		STEPS,
		advance,
		back,
		readProgress,
		stepIndex,
		writeProgress,
		type Progress,
		type StepId
	} from './steps';

	/** Why nothing crawls: said above every step, and the parts that show the crawl stay out. */
	interface Hold {
		kind: 'waiting' | 'restart' | 'vpn_down';
		text: string;
		/** Opens the page that ends it; the VPN's own hold ends by itself. */
		act?: { label: string; go: () => void };
	}
	let { hold }: { hold?: Hold } = $props();
	setContext('wizard-held', () => hold !== undefined);

	interface Body {
		save?: () => Promise<boolean>;
		needsRestart?: () => boolean;
	}
	type Loaded = Component<{ progress: Progress }, Body>;

	const LOADERS: Record<StepId, () => Promise<{ default: unknown }>> = {
		network: () => import('./NetworkStep.svelte'),
		how: () => import('./HowStep.svelte'),
		intensity: () => import('./IntensityStep.svelte'),
		storage: () => import('./StorageStep.svelte'),
		download: () => import('./DownloadStep.svelte'),
		packs: () => import('./PackStep.svelte'),
		blocklists: () => import('../blocklists/WizardStep.svelte'),
		updates: () => import('./UpdatesStep.svelte'),
		done: () => import('./DoneStep.svelte')
	};

	const titles: Record<StepId, () => string> = {
		network: m.wizard_step_network,
		how: m.wizard_step_how,
		intensity: m.wizard_step_intensity,
		storage: m.wizard_step_storage,
		download: m.wizard_step_download,
		packs: m.wizard_step_packs,
		blocklists: m.blocklists_wizard_title,
		updates: m.wizard_step_updates,
		done: m.wizard_step_done
	};

	const pastTitles: Record<(typeof SETUP_STEPS)[number], () => string> = {
		legal: m.wizard_step_legal,
		token: m.auth_setup_step_token,
		password: m.auth_setup_step_password
	};

	// What a step puts below the Back/Continue row (the Network step's help): growth there moves nothing.
	let after = $state.raw<Snippet>();
	setContext('wizard-after', (s?: Snippet) => {
		after = s;
	});
	let progress = $state<Progress>(readProgress());
	const info = $derived(STEPS[stepIndex(progress.step)]!);
	const index = $derived(stepIndex(progress.step));
	let Step = $state<Loaded | undefined>();
	// The live counts load after the first view, with the steps that show them.
	let Live = $state.raw<Component>();
	$effect(() => {
		if (index > stepIndex('how') && !Live)
			void import('./LiveCounts.svelte').then(
				(mod) => (Live = mod.default),
				() => {}
			);
	});
	let failed = $state(false);
	let body = $state<Body>();
	let working = $state(false);
	let heading = $state<HTMLElement>();
	let generation = 0;

	// Loads the current step's chunk; a step whose chunk didn't load can only be retried by a
	// reload (browsers keep a failed module).
	$effect(() => {
		const id = progress.step;
		const mine = ++generation;
		Step = undefined;
		failed = false;
		LOADERS[id]().then(
			(mod) => {
				if (mine !== generation) return;
				Step = mod.default as Loaded;
			},
			() => {
				if (mine === generation) failed = true;
			}
		);
		return () => {
			++generation;
		};
	});

	function go(next: Progress) {
		progress = next;
		writeProgress(next);
		void tick().then(() => heading?.focus());
	}

	async function next() {
		if (working) return;
		working = true;
		try {
			// Steps that save say whether they did; the others just move on.
			const ok = body?.save ? await body.save() : true;
			if (ok) go(advance(progress, 'done', body?.needsRestart?.() ?? false));
		} finally {
			working = false;
		}
	}
	// A step that is saving can't be skipped meanwhile.
	const skip = () => {
		if (!working) go(advance(progress, 'skipped'));
	};
	const previous = () => go(back(progress));

	const status = (id: StepId): 'done' | 'skipped' | 'current' | 'later' =>
		id === progress.step
			? 'current'
			: progress.skipped.includes(id)
				? 'skipped'
				: progress.done.includes(id) || stepIndex(id) < index
					? 'done'
					: 'later';
	const statusText = {
		done: m.wizard_status_done,
		skipped: m.wizard_status_skipped,
		current: m.wizard_status_current,
		later: m.wizard_status_later
	};
	const statusIcon = { done: IconCheck, skipped: IconSkip, current: IconHere, later: IconLater };
	// /setup's steps first (always done), then this wizard's, numbered on from them.
	const rows = $derived<{ id: string; title: string; s: ReturnType<typeof status> }[]>([
		...SETUP_STEPS.map((id) => ({ id, title: pastTitles[id](), s: 'done' as const })),
		...STEPS.map((step) => ({ id: step.id, title: titles[step.id](), s: status(step.id) }))
	]);
	const primary = $derived(
		progress.step === 'network' || progress.step === 'how'
			? m.wizard_continue()
			: m.wizard_save_continue()
	);
</script>

<div class="mx-auto flex max-w-xl flex-col gap-6 px-4 py-8" data-testid="wizard">
	<header class="flex flex-col gap-1">
		<h1 class="w-fit max-w-full text-display font-semibold text-base-content outline-none">
			{m.wizard_title()}
		</h1>
		<p class="text-body text-muted-text">{m.wizard_lead()}</p>
	</header>

	{#if hold}
		<div data-testid="wizard-hold" data-state={hold.kind}>
			<Banner kind={hold.kind === 'vpn_down' ? 'warning' : 'info'} live={false}>
				{hold.text}
				{#snippet action()}
					{#if hold.act}<Button dense onclick={hold.act.go}>{hold.act.label}</Button>{/if}
				{/snippet}
			</Banner>
		</div>
	{/if}

	<nav aria-label={m.wizard_progress()} class="flex flex-col gap-2 text-small">
		<!-- Where you are, in one line, over a row of numbered marks. The marks' names and states are for
		     screen readers, which get the place from the list, so the line is hidden from them. -->
		<p class="font-semibold text-base-content" aria-hidden="true" data-testid="wizard-place">
			{m.wizard_place({
				step: formatCount(SETUP_STEPS.length + index + 1),
				total: formatCount(rows.length),
				title: titles[progress.step]()
			})}
		</p>
		<ol class="flex flex-wrap gap-2" data-testid="wizard-progress">
			{#each rows as r, i (r.id)}
				{@const Icon = statusIcon[r.s]}
				{@const now = r.s === 'current'}
				<li
					class="flex items-center gap-1 {now
						? 'font-semibold text-base-content'
						: 'text-muted-text'}"
					aria-current={now ? 'step' : undefined}
					data-testid="wizard-step-{r.id}"
					data-state={r.s}
				>
					<Icon aria-hidden="true" />
					<span
						>{formatCount(i + 1)}<span class="sr-only">. {r.title} · {statusText[r.s]()}</span
						></span
					>
				</li>
			{/each}
		</ol>
	</nav>

	<section class="flex flex-col gap-4" aria-labelledby="wizard-heading">
		<h2
			id="wizard-heading"
			bind:this={heading}
			tabindex="-1"
			class="w-fit max-w-full text-title font-semibold text-base-content"
		>
			{titles[progress.step]()}
		</h2>
		{#if failed}
			<Banner kind="error">
				{m.wizard_load_failed()}
				{#snippet action()}
					<Button dense onclick={() => location.reload()}>{m.wizard_reload()}</Button>
				{/snippet}
			</Banner>
		{:else if Step}
			<Step bind:this={body} {progress} />
		{:else}
			<p class="text-muted-text" aria-busy="true">{m.wizard_loading()}</p>
		{/if}
	</section>

	<!-- The crawler is already running, unless something holds it, so the steps after "How it works" show what it has found. -->
	{#if index > stepIndex('how') && Live && !hold}
		<Live />
	{/if}

	{#if progress.step !== 'done' && Step}
		<div class="flex flex-wrap items-center gap-3">
			{#if index > 0}
				<Button onclick={previous} disabled={working}>{m.wizard_back()}</Button>
			{/if}
			<Button variant="primary" onclick={() => void next()} loading={working} disabled={!Step}>
				{primary}
			</Button>
			{#if info.optional}
				<Button variant="quiet" onclick={skip} disabled={working || !Step}>{m.wizard_skip()}</Button
				>
			{/if}
		</div>
	{/if}

	{#if after}{@render after()}{/if}
</div>

<style>
	/* The step heading takes focus on each step; the ring hugs its text, like the page heading. */
	#wizard-heading:focus-visible {
		outline: var(--focus-ring-width) solid var(--color-primary);
		outline-offset: var(--focus-ring-offset);
	}
</style>
