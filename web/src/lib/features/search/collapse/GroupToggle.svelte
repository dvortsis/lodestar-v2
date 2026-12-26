<script lang="ts">
	// The toolbar's "Group versions" switch (§10.4: a parameter, not a filter). Its label says what
	// on means (UI review I4). While group data isn't ready the switch stays usable and the toolbar
	// says why the rows come ungrouped (owner §2.66 item 2; `describedby` names that line). It reads
	// the account's choice when it mounts (with the first answer).
	import { onMount } from 'svelte';
	import { FOCUS_RING } from '$lib/ui/classes';
	import { m } from '$lib/paraglide/messages.js';
	import { grouping } from './grouping.svelte';

	interface Props {
		on: boolean;
		/** The id of the line saying why the rows came ungrouped, while it shows. */
		describedby?: string;
		class?: string;
		onchange: (on: boolean) => void;
	}
	let { on, describedby, class: className = '', onchange }: Props = $props();
	// The account's choice, read once per visit: it applies from the next search (grouping.svelte.ts).
	onMount(() => void grouping.load());
</script>

<!-- The Toggle primitive's markup (ui/fields/Toggle.svelte), without its two-way binding: the URL
     owns the value, and the binding would bring Svelte's bind runtime into the toolbar. So the
     switch shows `on` and only `on`: a press asks for the change and puts back its own flip, and
     the switch moves when the new `on` arrives (a change that never lands leaves it as it was). The
     toolbar shows it twice (among its controls and in More), so it carries no test id. -->
<label
	class="inline-flex cursor-pointer min-h-(--control-height-dense) items-center gap-2 text-caption pointer-coarse:min-h-(--target-min) {className}"
>
	<input
		type="checkbox"
		role="switch"
		class="toggle border-field-border {FOCUS_RING}"
		checked={on}
		aria-describedby={describedby}
		onclick={(e) => {
			// Put the box back by hand rather than cancel the click: a cancelled click restores the old
			// state after the browser has run the handler's microtasks, which can be after the new `on`
			// has already landed, and the switch would then show the old value.
			e.currentTarget.checked = on;
			onchange(!on);
		}}
	/>
	<span>{m.search_collapse_toggle()}</span>
</label>
