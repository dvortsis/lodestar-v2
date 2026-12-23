<script lang="ts">
	// The wizard's first step (§10.10.10, owner §2.38), and the sign-in gate's: the Legal Notice's
	// summary with the full text one click away (owner §2.126), rendered from the server's built-in
	// copy, and the required "I have read the Legal Notice" box, unticked by default. The box and the
	// form's button (`children`) stay in view in a bar at the bottom of the window. It saves nothing
	// itself: /setup sends `notice.version` with the password (POST /setup), the gate accepts it, and
	// the server refuses any other version (409 notice_required), which brings this step back with the
	// new text.
	import { tick, type Snippet } from 'svelte';
	import IconWarning from '~icons/ph/warning-circle-bold';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import NoticeBox from '../auth/NoticeBox.svelte';
	import type { LegalNotice } from '../auth/notice';

	interface Props {
		/** The notice shown; `null` until it loads, and again to load a newer one. */
		notice?: LegalNotice | null;
		/** The box. */
		read?: boolean;
		/** Why Continue refused: not ticked, or the notice changed. */
		error?: 'unchecked' | 'changed';
		/** Move focus to the notice once it has loaded, so a keyboard user can scroll it. */
		focusOnLoad?: boolean;
		onchange?: () => void;
		/** See LegalNotice: 3 where a screen heading already names the notice. */
		level?: 2 | 3;
		/** Under the box, in the bar: the form's alert and its button. */
		children?: Snippet;
	}

	let {
		notice = $bindable(null),
		read = $bindable(false),
		error,
		focusOnLoad = false,
		onchange,
		level = 3,
		children
	}: Props = $props();

	let root = $state<HTMLDivElement>();
	let focused = false;
	$effect(() => {
		if (!notice || !focusOnLoad || focused) return;
		focused = true;
		void tick().then(() =>
			root
				?.querySelector<HTMLElement>('[data-testid="legal-summary"], [data-testid="legal-notice"]')
				?.focus()
		);
	});

	// What takes focus stops above the bar, never behind it (WCAG 2.4.11).
	let bar = $state(0);
	$effect(() => {
		const { style } = document.documentElement;
		style.scrollPaddingBottom = `${bar}px`;
		return () => (style.scrollPaddingBottom = '');
	});

	const message = $derived(
		error === 'unchecked'
			? m.wizard_legal_unchecked()
			: error === 'changed'
				? m.wizard_legal_changed()
				: undefined
	);
</script>

<div
	bind:this={root}
	style:--legal-bar="{bar}px"
	class="step flex flex-col gap-4"
	data-testid="legal-step"
>
	<NoticeBox bind:notice {level} summary />
	<!-- Always drawn, so the notice arriving moves nothing; it can't be ticked before then. -->
	<div
		bind:offsetHeight={bar}
		class="bar sticky bottom-0 z-10 flex flex-col gap-3 border-t border-base-300 bg-base-200 py-3"
		data-testid="legal-bar"
	>
		<div class="box flex flex-col gap-1">
			<Checkbox
				bind:checked={read}
				name="notice"
				label={m.wizard_legal_confirm()}
				required
				disabled={!notice}
				aria-invalid={message ? true : undefined}
				aria-describedby={message ? 'notice-error' : undefined}
				onchange={() => onchange?.()}
			/>
			{#if message}
				<!-- Not ticked: focus goes to the box, which reads this out. Changed: nothing else would. -->
				<p
					id="notice-error"
					role={error === 'changed' ? 'alert' : undefined}
					class="flex items-start gap-1 text-small text-base-content"
					data-testid="field-error"
				>
					<IconWarning class="mt-0.5 size-4 shrink-0 text-error" aria-hidden="true" />
					<span>{message}</span>
				</p>
			{/if}
		</div>
		{@render children?.()}
	</div>
</div>

<style>
	/* Sticky, the bar can't rise above the step, whose top is under the logo and headings: on a phone,
	   in a short window or with large text that may be out of view. So it's fixed to the window, as wide
	   as the page's column (AuthPage), and the step ends above it. Only in a window tall enough for all
	   of that does it stay with the step, whose end may be well above the window's. */
	@media (width < 30rem) or (height < 60rem) {
		.step {
			padding-block-end: var(--legal-bar);
		}
		.bar {
			position: fixed;
			inset-inline: 0;
			padding-inline: max(calc(var(--spacing) * 4), calc(50% - var(--container-sm) / 2));
			/* Never more than half the window: with an alert in it, or very large text, it scrolls. */
			max-block-size: 50svh;
			overflow-y: auto;
		}
	}
	/* In a very short window (a zoomed desktop, a phone on its side) the box and Continue share a row,
	   under any alert. */
	@media (height < 30rem) {
		.bar {
			flex-flow: row wrap;
			align-items: center;
			padding-block: calc(var(--spacing) * 2);
		}
		.box {
			flex: 1 1 10rem;
		}
		.bar > :global(:not(.box, button)) {
			order: -1;
			flex-basis: 100%;
		}
	}
</style>
