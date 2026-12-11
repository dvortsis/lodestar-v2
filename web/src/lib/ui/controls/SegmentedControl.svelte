<script lang="ts" module>
	export interface SegmentOption {
		value: string;
		label: string;
		disabled?: boolean;
	}
</script>

<script lang="ts">
	import { FOCUS_RING, TARGET_MIN } from '../classes';

	interface Props {
		options: SegmentOption[];
		value: string;
		/** Accessible name of the group. */
		label: string;
		/**
		 * The group is one control, 40 px (`--control-height`) or 32 px dense
		 * (`--control-height-dense`). Its options are 32 px: inside the default group's 2 px inset,
		 * or filling the dense group edge to edge, over its border (§10.2, review I23). They keep
		 * the group's 8 px radius in both, so a dense option's corner stays inside the outline.
		 */
		dense?: boolean;
		onchange?: (value: string) => void;
		class?: string;
	}

	let {
		options,
		value = $bindable(),
		label,
		dense = false,
		onchange,
		class: className = ''
	}: Props = $props();

	let buttons: HTMLButtonElement[] = $state([]);

	function select(next: string) {
		if (next === value) return;
		value = next;
		onchange?.(next);
	}

	// Radio-group semantics: one tab stop (the checked radio), arrows move and select (wrapping).
	function onkeydown(event: KeyboardEvent, index: number) {
		const enabled = options.flatMap((o, i) => (o.disabled ? [] : [i]));
		const at = enabled.indexOf(index);
		let next: number | undefined;
		if (event.key === 'ArrowRight' || event.key === 'ArrowDown') {
			next = enabled[(at + 1) % enabled.length];
		} else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') {
			next = enabled[(at - 1 + enabled.length) % enabled.length];
		} else if (event.key === 'Home') {
			next = enabled[0];
		} else if (event.key === 'End') {
			next = enabled[enabled.length - 1];
		} else return;
		event.preventDefault();
		const target = next === undefined ? undefined : options[next];
		if (!target) return;
		select(target.value);
		buttons[next!]?.focus();
	}

	const tabbable = $derived(
		options.some((o) => o.value === value && !o.disabled)
			? value
			: options.find((o) => !o.disabled)?.value
	);
</script>

<div
	role="radiogroup"
	aria-label={label}
	class="inline-flex items-center gap-0.5 rounded-field border border-field-border bg-base-100 {dense
		? 'min-h-(--control-height-dense)'
		: 'min-h-(--control-height) p-0.5'} {className}"
>
	{#each options as option, i (option.value)}
		<button
			bind:this={buttons[i]}
			type="button"
			role="radio"
			aria-checked={option.value === value}
			disabled={option.disabled}
			tabindex={option.value === tabbable ? 0 : -1}
			class="-my-px min-h-(--control-height-dense) rounded-field px-3 text-body transition-colors duration-(--duration-fast) {option.value ===
			value
				? 'border border-primary bg-selected font-medium text-base-content'
				: 'border border-transparent text-muted-text hover:bg-hover'} disabled:opacity-60 {FOCUS_RING} {TARGET_MIN}"
			onclick={() => !option.disabled && select(option.value)}
			onkeydown={(e) => onkeydown(e, i)}
		>
			{option.label}
		</button>
	{/each}
</div>
