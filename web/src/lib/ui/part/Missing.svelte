<script module lang="ts">
	// How many of these are on the page: when several parts fail together, one is announced.
	let shown = 0;
	/** Whether a line that comes now is the only one, so the one to announce. */
	export const first = () => shown++ === 0;
</script>

<script lang="ts">
	// Stands where a part of the page should be whose code couldn't load (part.ts): one calm line, in
	// the search bar's words.
	import { m } from '$lib/paraglide/messages.js';

	const role = first() ? 'alert' : undefined;
	$effect(() => () => void shown--);

	// In place of a list, it has no row to go to.
	export const move = () => {};
	export const moveTo = move;
</script>

<p class="text-small text-muted-text" {role} data-testid="part-missing">
	{m.search_query_part_failed()}
</p>
