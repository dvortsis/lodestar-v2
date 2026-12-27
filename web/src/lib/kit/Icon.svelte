<script lang="ts">
	// The kit's icons: a 20 px grid, a 1.6 px line, `currentColor`. The control around one names it.
	import { ICONS, type IconName } from './icons.gen';
	let { name, size = 20 }: { name: IconName; size?: number } = $props();
</script>

<svg
	aria-hidden="true"
	width={size}
	height={size}
	viewBox="0 0 20 20"
	fill="none"
	stroke="currentColor"
	stroke-width="1.6"
	stroke-linecap="round"
	stroke-linejoin="round"><path d={ICONS[name]} /></svg
>
