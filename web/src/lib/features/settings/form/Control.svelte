<script lang="ts">
	// The built-in controls of §10.10.4's table, by the name `widgetFor` picked. Each reads the
	// field from the form and writes back through `form.set`; validation runs on blur. A text input
	// is here; a toggle is the field's header (`SettingField`), and the rest load per type
	// (`LazyControl`, `controls.svelte.ts`).
	import Input from '$lib/ui/fields/Input.svelte';
	import LazyControl from './LazyControl.svelte';
	import type { SettingsForm } from './form.svelte';
	import type { FieldKey } from './types';
	import type { BuiltinWidget, FieldControlProps } from './widgets';

	interface Props {
		form: SettingsForm;
		key: FieldKey;
		widget: BuiltinWidget;
		mono: boolean;
		controlProps: FieldControlProps;
		/** The field's label, for controls that carry their own (segmented, radio, the lazy ones). */
		label: string;
		dense?: boolean;
	}

	let { form, key, widget, mono, controlProps, label, dense = false }: Props = $props();

	const f = $derived(form.field(key));
	const blur = () => form.blur(key);
</script>

{#if widget === 'text'}
	<Input
		{...controlProps}
		{dense}
		{mono}
		value={typeof f.value === 'string' ? f.value : ''}
		readonly={f.locked}
		class={f.locked ? 'text-base-content' : ''}
		spellcheck={mono ? false : undefined}
		autocomplete="off"
		oninput={(e) => form.set(key, e.currentTarget.value)}
		onblur={blur}
	/>
{:else}
	<LazyControl builtin={widget} {form} {key} {controlProps} {label} {dense} />
{/if}
