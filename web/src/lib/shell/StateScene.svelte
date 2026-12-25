<script lang="ts">
	// A state illustration (§10.19): decorative (`alt=""`), the variant follows the active theme's
	// mode, a 12 px frame, no animation, lazy. The parent puts the copy and the next step first in
	// the DOM. The slot in StateScreen hides it under 600 px of viewport height.
	import { scenes, type SceneId } from '$lib/brand/scenes.generated';
	import { illustrationsOff } from './illustrations';
	import { themeMode } from './theme-mode';

	let { id, onlost }: { id: SceneId; onlost?: () => void } = $props();

	// Not rendered when off, so no image is fetched.
	const shown = !illustrationsOff();
	const scene = $derived(scenes.find((s) => s.id === id && s.mode === themeMode()));
</script>

{#if shown && scene}
	<!-- Heard here on its way down: `onerror` on the image itself puts a Svelte helper in the runtime
	     that every page loads first. -->
	<picture
		data-scene
		class="block overflow-hidden rounded-box bg-base-100"
		onerrorcapture={(e) => {
			(e.currentTarget as HTMLElement).hidden = true;
			onlost?.();
		}}
	>
		<source type="image/avif" srcset={scene.srcset.avif} sizes="160px" />
		<source type="image/webp" srcset={scene.srcset.webp} sizes="160px" />
		<img
			src={scene.srcset.webp.split(' ')[0]}
			alt=""
			width={scene.width}
			height={scene.height}
			loading="lazy"
			decoding="async"
			class="h-(--art-height-small) w-auto large:h-(--art-height-large)"
		/>
	</picture>
{/if}
