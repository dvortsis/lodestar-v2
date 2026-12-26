<script lang="ts">
	import WelcomePage from '$lib/features/auth/WelcomePage.svelte';
	import { m } from '$lib/paraglide/messages.js';

	// As `pageTitle` (shell/page-title.svelte.ts), here: smaller than its chunk.
	$effect(() => {
		document.title = `${m.wizard_title()} · Lodestar`;
	});
</script>

<WelcomePage />
