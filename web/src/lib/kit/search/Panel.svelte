<script lang="ts">
	// The details panel in the kit's markup, with the old drawer's behaviour: it doesn't trap focus,
	// which goes to the title on opening; Esc closes it when it lies over the page, and returns focus.
	import type { Snippet } from 'svelte';
	import Icon from '../Icon.svelte';

	interface Props {
		title: string;
		closeLabel: string;
		resizeLabel: string;
		/** Beside the page it's part of it: Esc leaves it open (kit, behavior.md) and goes back to the row. */
		beside: boolean;
		/** Its width in px can be dragged, and is the caller's to keep. */
		onwidth: (width: number) => void;
		onclose: () => void;
		/** Focus goes back to where the panel was opened from. */
		onleave: () => void;
		children: Snippet;
	}
	let { title, closeLabel, resizeLabel, beside, onwidth, onclose, onleave, children }: Props =
		$props();
	const id = $props.id();
	const MIN = 300;
	const MAX = 720;
	let aside: HTMLElement;
	let heading: HTMLElement;
	let width = $state(0);
	$effect(() => heading.focus({ preventScroll: true }));

	const set = (w: number) => onwidth(Math.round(Math.min(MAX, Math.max(MIN, w))));
	function onkeydown(e: KeyboardEvent) {
		if (e.key !== 'Escape' || e.defaultPrevented) return;
		// Esc belongs to a menu or popover opened from inside the panel first.
		if ((e.target as Element).matches('[aria-haspopup][aria-expanded="true"]')) return;
		e.preventDefault();
		if (beside) onleave();
		else onclose();
	}
	function handleKey(e: KeyboardEvent) {
		const by = { ArrowLeft: 16, ArrowRight: -16, Home: MAX, End: -MAX }[e.key];
		if (!by) return;
		e.preventDefault();
		e.stopPropagation();
		set(aside.offsetWidth + by);
	}
	function handleDown(e: PointerEvent) {
		if (e.button) return;
		const handle = e.currentTarget as HTMLElement;
		const [from, was] = [e.clientX, aside.offsetWidth];
		handle.setPointerCapture(e.pointerId);
		handle.dataset.dragging = '';
		const move = (m: PointerEvent) => set(was + from - m.clientX);
		const up = () => {
			delete handle.dataset.dragging;
			handle.removeEventListener('pointermove', move);
		};
		handle.addEventListener('pointermove', move);
		handle.addEventListener('lostpointercapture', up, { once: true });
	}
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<aside
	class="inspector-drawer"
	aria-labelledby="{id}-title"
	bind:this={aside}
	bind:offsetWidth={width}
	{onkeydown}
	data-testid="drawer"
>
	<header class="drawer-header">
		<h2 id="{id}-title" tabindex="-1" bind:this={heading} {title}>{title}</h2>
		<button
			type="button"
			class="icon-button"
			aria-label={closeLabel}
			title={closeLabel}
			onclick={onclose}><Icon name="close" /></button
		>
	</header>
	{@render children()}
</aside>
<!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
<div
	class="resize-handle pane-handle"
	role="separator"
	aria-orientation="vertical"
	aria-label={resizeLabel}
	aria-valuemin={MIN}
	aria-valuemax={MAX}
	aria-valuenow={width}
	tabindex="0"
	onkeydown={handleKey}
	onpointerdown={handleDown}
></div>
