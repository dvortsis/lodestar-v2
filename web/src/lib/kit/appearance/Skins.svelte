<script lang="ts">
	// The five skins as cards, each a small frame drawn in the colours that are on now: a change of skin
	// keeps them, so this is what a choice brings.
	import { m } from '$lib/paraglide/messages.js';
	import { SKINS, look, type Skin } from '../look.svelte';

	let { dark, onskin }: { dark: boolean; onskin: (to: Skin, from: Skin) => void } = $props();
	const NAME: Record<Skin, () => string> = {
		modern: m.look_skin_modern,
		'retro-90s': m.look_skin_retro_90s,
		minimalistic: m.look_skin_minimalistic,
		'retro-futuristic': m.look_skin_retro_futuristic,
		futuristic: m.look_skin_futuristic
	};
	let failed = $state(false);
	async function pick(id: Skin) {
		const was = look.skin;
		try {
			failed = false;
			await look.setSkin(id);
			onskin(id, was);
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
		<button
			type="button"
			class="skin-card"
			aria-pressed={look.skin === id}
			data-testid="skin-{id}"
			onclick={() => void pick(id)}
		>
			<span aria-hidden="true" class="skin-preview-mini" data-skin={id}
				><span class="mini-rail"></span><span class="mini-header"></span><span class="mini-results"
					><i></i><i></i><i></i></span
				></span
			>
			<strong>{NAME[id]()}</strong>
		</button>
	{/each}
</div>
{#if failed}<p role="alert" class="look-error">{m.look_skin_failed()}</p>{/if}
