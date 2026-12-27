<script lang="ts">
	// Home's place in the new frame (UI-look): the page itself comes with its own slice.
	import { resolve } from '$app/paths';
	import { m } from '$lib/paraglide/messages.js';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	pageTitle(() => m.look_nav_home());
</script>

<div class="page-bar">
	<header class="page-header">
		<div class="page-heading"><h1 tabindex="-1">{m.look_nav_home()}</h1></div>
	</header>
</div>
<div class="browse-state">
	<p>{m.look_home_later()}</p>
	<a class="primary-btn" href={resolve('/search')}>{m.look_home_search()}</a>
</div>
