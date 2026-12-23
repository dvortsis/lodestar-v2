<script lang="ts">
	// The one modal shell behind Dialog (centred) and Sheet (edge-attached). Focus is trapped while
	// open and restored to the invoker on close (§10.13). Not for direct use by features.
	import { Dialog } from 'bits-ui';
	import type { Snippet } from 'svelte';
	import IconX from '~icons/ph/x-bold';
	import './overlays.css';

	interface Props {
		/** The visible, labelled title (the dialog's accessible name). */
		title: string;
		closeLabel: string;
		description?: string;
		children: Snippet;
		footer?: Snippet;
		trigger?: Snippet<[{ props: Record<string, unknown> }]>;
		open?: boolean;
		onOpenChange?: (open: boolean) => void;
		/** `top`: a fixed top edge, for content that changes height while it's used (the palette). */
		placement: 'center' | 'top' | 'left' | 'right' | 'bottom';
		/** Pass `false` to render the title for assistive tech only. */
		showTitle?: boolean;
		/** Where focus starts on open; when it returns nothing, the first focusable element. */
		initialFocus?: () => HTMLElement | null | undefined;
	}
	let {
		title,
		closeLabel,
		description,
		children,
		footer,
		trigger,
		open = $bindable(false),
		onOpenChange,
		placement,
		showTitle = true,
		initialFocus
	}: Props = $props();

	// Bits restores focus to the trigger; with no trigger (opened from code) restore to whatever
	// held focus when the modal opened.
	let invoker: Element | null = null;
	$effect(() => {
		if (open) invoker = document.activeElement;
	});
	function restoreFocus(event: Event) {
		if (trigger) return;
		event.preventDefault();
		if (invoker instanceof HTMLElement && invoker.isConnected) invoker.focus();
	}

	function focusInitial(event: Event) {
		const el = initialFocus?.();
		if (!el) return;
		event.preventDefault();
		el.focus();
	}

	// A body that scrolls is a Tab stop, so the arrow keys can reach text with no control beside it.
	// Asked at each key, before Tab moves on, since what's in it changes while it's open.
	function onkeydowncapture(event: KeyboardEvent & { currentTarget: HTMLElement }) {
		const body = event.currentTarget.querySelector<HTMLElement>('.ls-body')!;
		const scrolls = body.scrollHeight > body.clientHeight;
		body.tabIndex = scrolls ? 0 : -1;
		// Named only then: a group around every dialog's controls would say its title twice.
		body.role = scrolls ? 'group' : null;
		body.ariaLabel = scrolls ? title : null;
	}

	const panel: Record<Props['placement'], string> = {
		center:
			'ls-dialog fixed inset-x-4 top-1/2 mx-auto max-h-4/5 max-w-lg -translate-y-1/2 rounded-sheet',
		top: 'ls-dialog fixed inset-x-4 top-3/20 mx-auto max-h-4/5 max-w-lg rounded-sheet',
		right: 'ls-sheet fixed inset-y-0 right-0 w-full max-w-(--drawer-overlay-width) rounded-s-sheet',
		left: 'ls-sheet fixed inset-y-0 left-0 w-full max-w-(--drawer-overlay-width-narrow) rounded-e-sheet',
		bottom: 'ls-sheet fixed inset-x-0 bottom-0 max-h-4/5 rounded-t-sheet'
	};
</script>

<Dialog.Root bind:open {onOpenChange}>
	{#if trigger}
		<Dialog.Trigger>
			{#snippet child({ props })}
				{@render trigger({ props })}
			{/snippet}
		</Dialog.Trigger>
	{/if}
	<Dialog.Portal>
		<!-- One layer for both: a modal opened over another puts its backdrop over that one. -->
		<Dialog.Overlay class="ls-overlay fixed inset-0 z-50 bg-backdrop" />
		<Dialog.Content
			onOpenAutoFocus={focusInitial}
			onCloseAutoFocus={restoreFocus}
			{onkeydowncapture}
			data-side={placement === 'center' ? undefined : placement}
			class="{panel[
				placement
			]} z-50 flex flex-col overflow-auto border border-base-300 bg-base-100 text-body text-base-content"
		>
			<div class="flex items-start justify-between gap-3 p-4">
				<Dialog.Title class={showTitle ? 'text-title font-semibold' : 'sr-only'}>
					{title}
				</Dialog.Title>
				<Dialog.Close
					aria-label={closeLabel}
					class="ls-focus inline-flex size-(--control-height-dense) shrink-0 items-center justify-center rounded-field hover:bg-hover pointer-coarse:size-(--target-min)"
				>
					<IconX class="size-(--icon-size-nav)" aria-hidden="true" />
				</Dialog.Close>
			</div>
			{#if description}
				<Dialog.Description class="px-4 pb-2 text-muted-text">{description}</Dialog.Description>
			{/if}
			<!-- `relative` holds text that's hidden from view inside it, which would stretch the panel. -->
			<div class="ls-body relative min-h-0 flex-1 overflow-y-auto px-4 pb-4">
				{@render children()}
			</div>
			{#if footer}
				<div class="ls-footer flex flex-wrap justify-end gap-2 border-t border-base-300 p-4">
					{@render footer()}
				</div>
			{/if}
		</Dialog.Content>
	</Dialog.Portal>
</Dialog.Root>
