<script lang="ts">
	// The five skins as cards, each a small frame drawn in the colours that are on now: a change of skin
	// keeps them, so this is what a choice brings.
	import { m } from '$lib/paraglide/messages.js';
	import Icon from '../Icon.svelte';
	import { SKINS, look, type Skin } from '../look.svelte';

	interface Props {
		dark: boolean;
		/** The colours that are on, and whether they can't be changed. */
		theme: string;
		locked: boolean;
		onskin: (to: Skin, from: Skin, own: boolean) => void;
	}
	let { dark, theme, locked, onskin }: Props = $props();
	const NAME: Record<Skin, () => string> = {
		modern: m.look_skin_modern,
		'retro-90s': m.look_skin_retro_90s,
		minimalistic: m.look_skin_minimalistic,
		'retro-futuristic': m.look_skin_retro_futuristic,
		futuristic: m.look_skin_futuristic
	};
	let failed = $state(false);
	async function pick(id: Skin, own = false) {
		const was = look.skin;
		try {
			failed = false;
			await look.setSkin(id);
			onskin(id, was, own);
		} catch {
			failed = true;
		}
	}
</script>

<div
	class="skin-gallery"
	data-scheme={dark ? 'dark' : 'light'}
	role="group"
	aria-label={m.look_skin()}
>
	{#each SKINS as id (id)}
		<div class="look-skin">
			<button
				type="button"
				class="skin-card"
				aria-pressed={look.skin === id}
				data-testid="skin-{id}"
				onclick={() => void pick(id)}
			>
				<span aria-hidden="true" class="skin-preview-mini" data-skin={id}
					><span class="mini-rail"></span><span class="mini-header"></span><span
						class="mini-results"><i></i><i></i><i></i></span
					></span
				>
				<strong>{NAME[id]()}</strong>
			</button>
			<button
				type="button"
				class="link-button"
				disabled={locked}
				aria-pressed={look.skin === id && theme === `skin-${id}`}
				aria-label={m.look_skin_own_of({ name: NAME[id]() })}
				data-testid="skin-{id}-own"
				onclick={() => void pick(id, true)}
				>{#if look.skin === id && theme === `skin-${id}`}<Icon
						name="check"
						size={14}
					/>{/if}{m.look_skin_own()}</button
			>
		</div>
	{/each}
</div>
{#if failed}<p role="alert" class="look-error">{m.look_skin_failed()}</p>{/if}
