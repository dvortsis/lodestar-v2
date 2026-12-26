import { tick } from 'svelte';

// Whether the page is at least x-large (§10.15). Svelte's own MediaQuery would bring 1.2 kB with it.
export function wideScreen() {
	const query = matchMedia('(min-width: 64rem)');
	let wide = $state(query.matches);
	$effect(() => {
		const gone = new AbortController();
		let still = false;
		// The controls are drawn anew in their other place: the one with focus keeps it, and the page
		// its place, as a tap far up leaves focus there.
		const change = () => {
			const held = document.activeElement as HTMLElement | null;
			const at = scrollY;
			wide = query.matches;
			void tick().then(() => {
				still = true;
				if (held?.dataset.testid && !held.isConnected)
					document
						.querySelector<HTMLElement>(`[data-testid="${held.dataset.testid}"]`)
						?.focus({ preventScroll: true });
				// The browser follows what's below as the controls come and go, by as much as it happened to
				// lay out in between.
				scrollTo(0, at);
				still = false;
			});
		};
		// The keyboard's focus moves out from under what stays on screen (the row; from x-large, the whole
		// bar). By itself: a browser may leave what is on screen where it is, whatever its scroll margin
		// (Chromium 156 does, 159 doesn't). Not for a press, which must not move what it's on: a date
		// field shows its focus then too. Nor for what is taller than the room.
		const clear = (e: Event) => {
			const el = e.target as Element;
			const stays = document.querySelector(wide ? '.ins-bar' : '.ins-bar-top')!;
			if (still || stays.contains(el) || !el.matches('.ins-page :focus-visible:not(:active)'))
				return;
			requestAnimationFrame(() => {
				const at = el.getBoundingClientRect();
				const over = stays.getBoundingClientRect();
				const by = at.top - over.bottom;
				if (by < 0 && at.bottom > over.top && at.height < innerHeight - over.bottom)
					scrollBy(0, by - 16);
			});
		};
		// Both go when the page does.
		query.addEventListener('change', change, gone);
		document.addEventListener('focusin', clear, gone);
		return () => gone.abort();
	});
	return {
		get current() {
			return wide;
		}
	};
}
