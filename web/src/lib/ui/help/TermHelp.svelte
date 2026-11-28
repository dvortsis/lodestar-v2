<script lang="ts">
	// "What's this?" (§10.14.1): a small button that opens a popover with a plain explanation of a
	// Lodestar term and a link to its help topic. Click, tap or keyboard, never hover only; Esc closes
	// it and focus returns to the button (Popover). Show it on a term's first use on a screen. Load it
	// lazily: it carries the Popover (Bits UI), which must stay out of a screen's first load.
	import { resolve } from '$app/paths';
	import { m } from '$lib/paraglide/messages.js';
	import IconButton from '../controls/IconButton.svelte';
	import Popover from '../overlays/Popover.svelte';
	import { TERMS, type TermKey } from './terms';

	interface Props {
		term: TermKey;
	}
	let { term }: Props = $props();
	const entry = $derived(TERMS[term]);
</script>

<Popover label={entry.label()}>
	{#snippet trigger({ props })}
		<IconButton
			{...props}
			dense
			label={m.help_whats_this_term({ term: entry.label() })}
			data-testid="term-help-{term}"
		>
			<span>?</span>
		</IconButton>
	{/snippet}
	<div class="flex max-w-(--prose-measure) flex-col gap-2">
		<p class="font-semibold">{entry.label()}</p>
		<p data-testid="term-help-text">{entry.text()}</p>
		<a class="link ls-focus target text-small" href="{resolve('/help')}#term-{term}"
			>{m.help_more()}</a
		>
	</div>
</Popover>
