<script lang="ts">
	// A full-page state (unreachable, not found, error): the explanation and the one next step come
	// first, the illustration follows (§10.19). Above x-large it sits beside the text (5/7 columns);
	// below, above it.
	import type { Snippet } from 'svelte';
	import type { SceneId } from '$lib/brand/scenes.generated';
	import { illustrationsOff } from './illustrations';
	import { PAGE_H1 } from '$lib/ui/layout/classes';

	interface Props {
		title: string;
		text: string;
		/** Small mono line, e.g. "Error 500". */
		code?: string;
		scene?: SceneId;
		/** It comes by itself, not with a navigation: a screen reader says it at once. */
		alert?: boolean;
		actions: Snippet;
	}
	let { title, text, code, scene, alert, actions }: Props = $props();

	// No art (it can't load, or illustrations are off): no frame, no room kept, and the text in the middle.
	let lost = $state(illustrationsOff());
	const art = $derived(!!scene && !lost);

	// The art loads on demand: its srcsets name every brand raster, which must stay out of the
	// first-load bundle (size-limit gate).
	let Scene = $state<typeof import('./StateScene.svelte').default>();
	$effect(() => {
		if (art)
			void import('./StateScene.svelte').then(
				(m) => (Scene = m.default),
				() => (lost = true)
			);
	});
</script>

<section
	class="ls-state mx-auto grid w-full max-w-4xl items-center gap-6 p-6 text-center {art
		? 'x-large:grid-cols-12 x-large:gap-8 x-large:text-start'
		: ''}"
	data-testid="state-screen"
>
	<div
		class="ls-state-text flex flex-col items-center gap-4 {art
			? 'x-large:col-span-7 x-large:items-start'
			: ''}"
	>
		<div role={alert ? 'alert' : undefined} class="contents">
			<h1 class={PAGE_H1} tabindex="-1">{title}</h1>
			<p class="max-w-(--prose-measure) text-body-lg text-muted-text">{text}</p>
		</div>
		{#if code}<p class="font-mono text-small text-muted-text">{code}</p>{/if}
		<div class="flex flex-wrap justify-center gap-2">{@render actions()}</div>
	</div>
	{#if scene && art}
		<div
			class="ls-scene-slot order-first flex min-h-(--art-height-small) justify-center large:min-h-(--art-height-large) x-large:order-none x-large:col-span-5 x-large:justify-end"
		>
			{#if Scene}<Scene id={scene} onlost={() => (lost = true)} />{/if}
		</div>
	{/if}
</section>

<style>
	/* A short window has no picture, so the text is in the middle there too. */
	@media (max-height: 599.98px) {
		.ls-scene-slot {
			display: none;
		}
		.ls-state {
			grid-template-columns: minmax(0, 1fr);
			text-align: center;
		}
		.ls-state-text {
			grid-column: auto;
			align-items: center;
		}
	}
	/* A page that couldn't load says the server can't be reached (+error.svelte), so the banner above it
	   doesn't, for a screen reader either. */
	:global(main:has([data-offline]) [data-reconnecting]) {
		display: none;
	}
</style>
