<script lang="ts">
	// A few choices of which one is on (kit: `.segmented-control`).
	interface Props {
		label: string;
		/** Names the setting, so that focus can come back to it after Undo. */
		field: string;
		options: readonly { value: string; label: string }[];
		value: string;
		disabled?: boolean;
		onchange: (value: string) => void;
	}
	let { label, field, options, value, disabled = false, onchange }: Props = $props();
</script>

<div class="segmented-control" role="group" aria-label={label} data-field={field}>
	{#each options as o (o.value)}
		<button
			type="button"
			aria-pressed={o.value === value}
			{disabled}
			onclick={() => o.value !== value && onchange(o.value)}>{o.label}</button
		>
	{/each}
</div>
