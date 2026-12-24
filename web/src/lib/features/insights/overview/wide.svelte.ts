// Whether the page is at least x-large (§10.15). Svelte's own MediaQuery would bring 1.2 kB with it.
export function wideScreen() {
	const query = matchMedia('(min-width: 64rem)');
	let wide = $state(query.matches);
	$effect(() => {
		const change = () => (wide = query.matches);
		query.addEventListener('change', change);
		return () => query.removeEventListener('change', change);
	});
	return {
		get current() {
			return wide;
		}
	};
}
