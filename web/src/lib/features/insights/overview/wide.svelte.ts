import { tick } from 'svelte';

// Whether the page is at least x-large (§10.15). Svelte's own MediaQuery would bring 1.2 kB with it.
export function wideScreen() {
	const query = matchMedia('(min-width: 64rem)');
	let wide = $state(query.matches);
	$effect(() => {
		// The controls are drawn anew in their other place: the one with focus keeps it, and the page
		// its place, as a tap far up leaves focus there.
		const change = () => {
			const held = document.activeElement as HTMLElement | null;
			wide = query.matches;
			void tick().then(() => {
				if (held?.dataset.testid && !held.isConnected)
					document
						.querySelector<HTMLElement>(`[data-testid="${held.dataset.testid}"]`)
						?.focus({ preventScroll: true });
			});
		};
		query.addEventListener('change', change);
		return () => query.removeEventListener('change', change);
	});
	return {
		get current() {
			return wide;
		}
	};
}
