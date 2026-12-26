<script lang="ts">
	// The sections of one torrent (§10.5), shared by the drawer and the /t/{hash} page. The title and
	// the primary action live in the container's header (the Drawer's, or the page's h1). Everything
	// below the fold (Contents, Parsed) and the error states load as separate chunks when needed, to
	// keep the first load inside the 15 KB budget (§10.1).
	import type { Component } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Skeleton from '$lib/ui/feedback/Skeleton.svelte';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import { showBidi } from '$lib/util/bidi';
	import { loaded, missing, part } from '$lib/ui/part/part';
	import { whenVisible } from './visible';
	import Provenance from './provenance/Provenance.svelte';
	import RelatedMount from './related/RelatedMount.svelte';
	import Summary from './summary/Summary.svelte';
	import { resolvedVia } from './parsed/labels';
	import type { DetailModel } from './model.svelte';
	import './detail.css';

	interface Props {
		model: DetailModel;
		mode: 'drawer' | 'page';
		/** "Back to Search" in the not-found state (the drawer closes; the page links). */
		onBack?: () => void;
	}
	let { model, mode, onBack }: Props = $props();

	// The page's title is its h1, so its sections are h2; the drawer's title is an h2.
	const level = $derived(mode === 'page' ? 2 : 3);
	const detail = $derived(model.detail);
	const hit = $derived(model.hit);
	const error = $derived(model.error);
	const rawName = $derived(detail?.name ?? hit?.name ?? '');

	// Lazy chunks, held as components once loaded (no {#await}: its runtime would ship with Search).
	let Contents = $state.raw<typeof import('./Contents.svelte').default>();
	let Parsed = $state.raw<typeof import('./parsed/Parsed.svelte').default>();
	let ErrorState = $state.raw<typeof import('./ErrorState.svelte').default>();
	let Adult = $state.raw<typeof import('./adult/AdultEnrichment.svelte').default>();
	let Swarm = $state.raw<typeof import('./swarm/Swarm.svelte').default>();
	let Technical = $state.raw<typeof import('./TechnicalDetails.svelte').default>();
	let Identified = $state.raw<typeof import('./identified/Identified.svelte').default>();
	let contentsAsked = false;
	let parsedAsked = false;
	let swarmAsked = false;
	// What the section holds until then, or instead.
	let SwarmBody = $state.raw<Component<{ lines?: number }>>(Skeleton);
	let technicalAsked = false;
	function loadContents() {
		if (contentsAsked) return;
		contentsAsked = true;
		void part(import('./Contents.svelte')).then((c) => (Contents = c));
	}
	function loadParsed() {
		if (parsedAsked) return;
		parsedAsked = true;
		void part(import('./parsed/Parsed.svelte')).then((c) => (Parsed = c));
	}
	function loadSwarm() {
		if (swarmAsked) return;
		swarmAsked = true;
		void import('./swarm/Swarm.svelte').then(
			(mod) => (Swarm = mod.default),
			() => missing().then((c) => (SwarmBody = c))
		);
	}
	function loadTechnical() {
		if (technicalAsked) return;
		technicalAsked = true;
		void part(import('./TechnicalDetails.svelte')).then((c) => (Technical = c));
	}
	// The full page has no fold to scroll to: its sections load at once, so it settles to one layout.
	$effect(() => {
		if (mode === 'page' && detail) {
			loadContents();
			loadParsed();
			loadSwarm();
			loadTechnical();
		}
	});
	// ErrorState on an error; the adult-enrichment section only when the API sent it (admin, Show
	// adult content on), so for everyone else its chunk never loads.
	$effect(() => {
		if (error && !loaded(ErrorState))
			void part(import('./ErrorState.svelte')).then((c) => (ErrorState = c));
		if (detail?.adult_enrichment)
			void part(import('./adult/AdultEnrichment.svelte')).then((c) => (Adult = c));
		// Likewise "Identified as": the API omits the field when it has nothing to show.
		if (detail?.identified_as && !loaded(Identified))
			void part(import('./identified/Identified.svelte')).then((c) => (Identified = c));
	});
</script>

<div class="ls-detail" data-testid="detail-view" data-mode={mode}>
	{#if hit?.title && rawName && hit.title !== rawName}
		<div class="ls-detail-stack">
			<span class="text-small text-muted-text">{m.raw_name()}</span>
			<Mono wrap><span data-testid="detail-raw-name">{showBidi(rawName)}</span></Mono>
			{#if hit.resolved_via}
				<span class="text-small text-muted-text" data-testid="detail-resolved-via"
					>{m.detail_resolved_via({ method: resolvedVia(hit.resolved_via) })}</span
				>
			{/if}
		</div>
	{/if}

	{#if error && ErrorState}
		<ErrorState {error} {onBack} {level} onRetry={() => model.retry()} />
	{/if}

	{#if detail}
		<Summary {detail} {hit} {level} />
		<div class="ls-detail-main">
			<Provenance provenance={detail.provenance} {level} />
			{#if Identified && detail.identified_as?.alternatives?.length}<Identified
					{detail}
					{level}
				/>{/if}
			{#if Adult && detail.adult_enrichment}<Adult {detail} {level} />{/if}
			<section
				class="ls-detail-section"
				aria-labelledby="detail-h-contents"
				data-section="contents"
				use:whenVisible={loadContents}
			>
				<div role="heading" aria-level={level} id="detail-h-contents">
					{m.detail_section_contents()}
				</div>
				{#if Contents}
					<Contents {detail} {hit} {level} />
				{:else}
					<div aria-busy="true"><Skeleton class="ls-detail-tree" /></div>
				{/if}
			</section>
			<section
				class="ls-detail-section"
				aria-labelledby="detail-h-parsed"
				data-section="parsed"
				use:whenVisible={loadParsed}
			>
				<div role="heading" aria-level={level} id="detail-h-parsed">
					{m.detail_section_parsed()}
				</div>
				{#if Parsed}
					<Parsed
						hash={detail.hash}
						{hit}
						attributes={detail.attributes}
						hitDone={model.hitDone}
						{level}
					/>
				{:else}
					<Skeleton lines={3} />
				{/if}
			</section>
			<div use:whenVisible={loadSwarm}>
				{#if Swarm}
					<Swarm {detail} {level} />
				{:else}
					<div class="ls-detail-section" aria-busy={SwarmBody === Skeleton}>
						<div role="heading" aria-level={level}>{m.detail_section_swarm()}</div>
						<SwarmBody lines={3} />
					</div>
				{/if}
			</div>
			<div use:whenVisible={loadTechnical}>
				{#if Technical}<Technical {detail} {hit} />{:else}<Skeleton lines={1} />{/if}
			</div>
			<RelatedMount {detail} {hit} {level} {mode} />
			<!-- Slot for Notes & labels (a follow-up), in story order. -->
		</div>
	{:else if !error}
		<div role="status" aria-busy="true" aria-label={m.detail_loading()}>
			<Skeleton lines={6} />
		</div>
	{/if}
</div>
