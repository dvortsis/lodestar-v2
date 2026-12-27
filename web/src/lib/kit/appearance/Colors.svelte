<script lang="ts">
	// Every set of colours in one list with a search: the skin's own, the 24 families (in the light or
	// the dark that is on), the kit's 30 palettes, and the browser's custom themes.
	import { onMount } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import type { ThemeEntry, ThemesFile } from '$lib/features/appearance/themes';
	import Icon from '../Icon.svelte';
	import { look } from '../look.svelte';

	interface Props {
		/** The family, skin set or palette the preferences name. */
		theme: string;
		dark: boolean;
		locked: boolean;
		themes: () => Promise<ThemesFile>;
		custom: () => ThemeEntry[];
		onpick: (theme: string) => void;
	}
	let { theme, dark, locked, themes, custom, onpick }: Props = $props();

	let file = $state.raw<ThemesFile>();
	let failed = $state(false);
	let find = $state('');
	onMount(() =>
		themes().then(
			(f) => (file = f),
			() => (failed = true)
		)
	);

	interface Swatch {
		id: string;
		name: string;
		below: boolean;
		/** None for Riverstone, which is in the stylesheet: its swatch reads that (`data-theme`). */
		colours?: Record<string, string>;
	}
	const mode = $derived(dark ? 'dark' : 'light');
	const swatch = (t: ThemeEntry, id = t.id): Swatch => ({
		id,
		name: t.family,
		below: t.contrast === 'below' || !!t.warn,
		colours: Object.fromEntries((t.keys ?? file!.keys).map((k, i) => [k, t.values[i]!]))
	});
	const base = (t: ThemeEntry) => t.id.replace(/-(light|dark)$/, '');
	const groups = $derived.by(() => {
		if (!file) return [];
		const all = file.themes;
		const ofMode = (list: ThemeEntry[]) =>
			list.filter((t) => t.mode === mode).map((t) => swatch(t, base(t)));
		const palettes = (scheme: string) =>
			all.filter((t) => t.fixed && t.mode === scheme).map((t) => swatch(t));
		const words = find.trim().toLowerCase();
		return [
			{
				label: m.look_colors_own(),
				list: ofMode(all.filter((t) => t.id.startsWith(`skin-${look.skin}-`)))
			},
			{
				label: m.look_colors_families(),
				list: [
					{ id: 'riverstone', name: 'Riverstone', below: false },
					...ofMode(all.filter((t) => t.group !== 'skin' && !t.fixed))
				]
			},
			{ label: m.look_colors_custom(), list: ofMode(custom()) },
			{ label: m.look_colors_palettes_light(), list: palettes('light') },
			{ label: m.look_colors_palettes_dark(), list: palettes('dark') }
		]
			.map((g) => ({ ...g, list: g.list.filter((s) => s.name.toLowerCase().includes(words)) }))
			.filter((g) => g.list.length);
	});
	const fixed = $derived(file?.themes.find((t) => t.id === theme && t.fixed));
	const CHIPS = [
		'--color-base-200',
		'--color-primary',
		'--color-accent-ink',
		'--color-warning',
		'--color-error'
	];
	const style = (s: Swatch) =>
		s.colours && Object.entries(s.colours).reduce((out, [k, v]) => `${out}${k}:${v};`, '');
</script>

{#if failed}
	<p role="alert" class="look-error">{m.appearance_picker_data_failed()}</p>
{:else}
	<label class="look-find">
		<Icon name="search" size={16} />
		<input
			type="search"
			placeholder={m.look_colors_find()}
			aria-label={m.look_colors_find()}
			bind:value={find}
			data-testid="colors-find"
		/>
	</label>
	{#if fixed}
		<p class="muted" data-testid="colors-fixed">
			{m.look_colors_fixed({
				name: fixed.family,
				mode: fixed.mode === 'dark' ? m.look_colors_fixed_dark() : m.look_colors_fixed_light()
			})}
		</p>
	{/if}
	{#each groups as group (group.label)}
		<section>
			<h3>{group.label}</h3>
			<div class="theme-gallery" role="group" aria-label={group.label}>
				{#each group.list as s (s.id)}
					<button
						type="button"
						class="theme-swatch"
						aria-pressed={theme === s.id}
						disabled={locked}
						style={style(s)}
						data-theme={s.colours ? undefined : `riverstone-${mode}`}
						data-testid="colors-{s.id}"
						onclick={() => onpick(s.id)}
					>
						{#if theme === s.id}<Icon name="check" size={16} />{/if}
						<span class="swatch-chips" aria-hidden="true"
							>{#each CHIPS as c (c)}<span style="background:var({c})"></span>{/each}</span
						>
						<span>{s.name}</span>
						{#if s.below}<small>{m.look_colors_below()}</small>{/if}
					</button>
				{/each}
			</div>
		</section>
	{:else}
		{#if file}<p class="muted">{m.look_colors_none({ text: find.trim() })}</p>{/if}
	{/each}
{/if}
