<script lang="ts">
	// Hover and focus open it, Esc closes it (Bits UI). Never the only home of essential content
	// (§10.13): the trigger keeps its own accessible name.
	import { Tooltip } from 'bits-ui';
	import type { Snippet } from 'svelte';
	import TooltipProvider from './TooltipProvider.svelte';
	import './overlays.css';

	interface Props {
		/** Empty: nothing opens, and the trigger stays the same element when words come or go. */
		content: string | Snippet;
		/** Renders the trigger element; spread `props` onto it. */
		trigger: Snippet<[{ props: Record<string, unknown> }]>;
		side?: 'top' | 'right' | 'bottom' | 'left';
		delayDuration?: number;
		open?: boolean;
		/** An ancestor <TooltipProvider> exists (the app root mounts one); don't wrap another. */
		shared?: boolean;
	}
	let {
		content,
		trigger,
		side = 'top',
		delayDuration = 300,
		open = $bindable(false),
		shared = false
	}: Props = $props();

	// Bits UI leaves a disabled root open, and it would show by itself once words come back: it's
	// closed when they go. A pending opening is caught too, as this reads `open`.
	$effect(() => {
		if (open && !content) open = false;
	});
	// The last words stay while the box fades out.
	let last = '' as string | Snippet;
	const shown = $derived(content ? (last = content) : last);
</script>

{#snippet tip()}
	<Tooltip.Root bind:open {delayDuration} disabled={!content}>
		<Tooltip.Trigger>
			{#snippet child({ props })}
				{@render trigger({ props })}
			{/snippet}
		</Tooltip.Trigger>
		<Tooltip.Portal>
			<Tooltip.Content
				{side}
				sideOffset={4}
				role="tooltip"
				class="ls-pop z-50 max-w-xs rounded-field border border-base-300 bg-base-100 px-2 py-1 text-small text-base-content"
			>
				{#if typeof shown === 'string'}{shown}{:else}{@render shown()}{/if}
			</Tooltip.Content>
		</Tooltip.Portal>
	</Tooltip.Root>
{/snippet}

{#if shared}
	{@render tip()}
{:else}
	<TooltipProvider>{@render tip()}</TooltipProvider>
{/if}
