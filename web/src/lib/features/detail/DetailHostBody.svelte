<script lang="ts">
	// The drawer the search page mounts (§10.5, §10.15). It shows while `page.state.detail` is set
	// and places itself: in flow from xx-large up, an overlay at x-large and large, and a full
	// screen view with Back below large. The browser's Back (popstate) clears the state and closes it.
	// In flow (owner §2.66): while the drawer is open the results track may narrow below
	// --results-min-width to a floor of --results-min-width-drawer (480 px), and the drawer narrows
	// towards --drawer-min-width until the window fits the stored width. So it sits beside the
	// results from 1366 px instead of covering them.
	import { onMount, onDestroy, setContext, tick, untrack } from 'svelte';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Drawer from '$lib/ui/overlays/Drawer.svelte';
	import { showBidi } from '$lib/util/bidi';
	import { tokenPx } from '$lib/ui/overlays/motion';
	import DetailActions from './DetailActions.svelte';
	import DetailView from './DetailView.svelte';
	import { setDrawerTarget } from './target';
	import { coverBackground } from './fullscreen';
	import { DetailModel } from './model.svelte';
	import { closeDetail, markClosed, openDetail, returnFocusTarget } from './open';
	import { want, wanted } from './section.svelte';
	import type { SearchHit } from './cache';
	import './detail.css';
	import './host.css';

	const STORAGE_KEY = 'lodestar.drawer.width';

	type Mode = 'inline' | 'overlay' | 'narrow' | 'full';
	const queries = {
		inline: '(min-width: 1366px)',
		overlay: '(min-width: 1024px)',
		narrow: '(min-width: 640px)'
	};
	// The grid's width left for the results and the drawer: less its padding, gaps and rail.
	let room = $state(0);
	let viewportMode = $state<Mode>('overlay');

	function readWidth(): number | undefined {
		try {
			const n = Number(localStorage.getItem(STORAGE_KEY));
			return Number.isFinite(n) && n > 0 ? n : undefined;
		} catch {
			return undefined;
		}
	}
	let stored = $state<number | undefined>(readWidth());
	function saveWidth(width: number) {
		stored = width;
		try {
			localStorage.setItem(STORAGE_KEY, String(width));
		} catch {
			// private mode or blocked storage: the width just doesn't persist
		}
	}

	const hash = $derived(page.state.detail?.hash ?? null);
	const open = $derived(hash !== null);
	const model = new DetailModel();
	let announce = $state('');
	// A new Drawer per open: its own `open` state can never disagree with the page state.
	let session = $state(0);
	let wasOpen = false;
	let everOpened = false;
	let openedWith = '';
	let container: HTMLDivElement;
	let gone = false;
	let closure = 0;
	const focusTarget = () => {
		const target = returnFocusTarget();
		return target?.isConnected
			? target
			: document.querySelector<HTMLElement>('[data-testid="query-editor"]');
	};
	onDestroy(() => {
		gone = true;
		model.destroy();
		setDrawerTarget(null);
		markClosed();
	});

	onMount(() => {
		// The key commands load after mount; they pull in the magnet code only when one runs.
		// A failed chunk load only leaves the shortcuts unregistered; the page works without them.
		void import('./commands').then(
			(mod) => mod.registerDetailCommands(),
			() => {}
		);
		if (typeof matchMedia !== 'function') return;
		const lists = (Object.entries(queries) as [keyof typeof queries, string][]).map(
			([name, q]) => [name, matchMedia(q)] as const
		);
		const update = () => {
			viewportMode = lists.find(([, l]) => l.matches)?.[0] ?? 'full';
		};
		const searchGrid = container.closest<HTMLElement>('.search-grid');
		const grid = searchGrid ?? container.parentElement;
		const measure = () => {
			if (!grid) return;
			const style = getComputedStyle(grid);
			room =
				grid.clientWidth -
				parseFloat(style.paddingLeft) -
				parseFloat(style.paddingRight) -
				(searchGrid ? 2 : 1) * (parseFloat(style.columnGap) || 0) -
				(searchGrid ? tokenPx('--rail-width', 264) : 0);
		};
		// DR-a-19 (§10.15): an overlay starts below the results toolbar, so the count and its controls
		// stay in view. Set on mount, before it's observed, so a drawer never paints at the grid's
		// top first; the observer runs before paint, so a toolbar that wraps or mounts moves the
		// drawer's top in the same frame.
		const results = searchGrid?.querySelector('#results');
		let bar: Element | null | undefined;
		const measureTop = () => {
			const now = results?.querySelector('[data-testid="results-toolbar"]');
			if (now !== bar) {
				if (bar) observer.unobserve(bar);
				if (now) observer.observe(now, { box: 'border-box' });
				bar = now;
			}
			container.style.setProperty(
				'--detail-overlay-top',
				`${now && grid && results ? results.getBoundingClientRect().top - grid.getBoundingClientRect().top + now.getBoundingClientRect().height : 0}px`
			);
		};
		const observer = new ResizeObserver(() => {
			measure();
			measureTop();
		});
		measure();
		measureTop();
		if (grid) observer.observe(grid);
		if (results) observer.observe(results);
		update();
		lists.forEach(([, l]) => l.addEventListener('change', update));
		return () => {
			observer.disconnect();
			lists.forEach(([, l]) => l.removeEventListener('change', update));
		};
	});

	const drawerMin = tokenPx('--drawer-min-width', 480);
	// In flow only if the drawer's minimum fits beside the results' floor (§2.66).
	const mode = $derived<Mode>(
		viewportMode === 'inline' && room < drawerMin + tokenPx('--results-min-width-drawer', 480)
			? 'overlay'
			: viewportMode
	);

	$effect(() => {
		if (!open || mode !== 'full' || !container) return;
		const restore = coverBackground(container);
		// Resizing an already open desktop drawer must move hidden focus into it too.
		if (!container.contains(document.activeElement))
			container.querySelector<HTMLElement>('h2[tabindex]')?.focus();
		return restore;
	});

	$effect(() => {
		if (hash) {
			closure++;
			untrack(() => {
				if (!wasOpen) {
					// Reopened: a fresh Drawer (the first one is already fresh).
					if (everOpened) session++;
					everOpened = true;
					openedWith = hash;
				}
				wasOpen = true;
				model.load(hash);
			});
			setDrawerTarget(hash);
		} else {
			model.destroy();
			setDrawerTarget(null);
			markClosed();
			// Closed by the browser's Back: focus has nowhere to be, so it goes back to the invoker.
			if (wasOpen) {
				wasOpen = false;
				const closed = ++closure;
				void tick().then(() => {
					if (gone || closed !== closure) return;
					const active = document.activeElement;
					// The outgoing drawer can still be mounted for its transition. Restore now
					// if it owns focus; leave any control the user chose outside it alone.
					if (!active || active === document.body || container?.contains(active))
						focusTarget()?.focus();
				});
			}
		}
	});

	// Sections open another torrent in this drawer (Related's rows) through this context, so they
	// never import `open.ts` themselves and /t, which has no drawer, never loads it. The key is a
	// plain string, written out in Related too: a shared module would be one more chunk to load.
	setContext('lodestar.detail.open', (next: string, hit: SearchHit) => openDetail(next, { hit }));

	// Show all opens Related directly: once that torrent is on screen, its section scrolls into
	// view (and, being near, loads). Asked once per open.
	$effect(() => {
		const asked = wanted();
		if (!asked || asked.hash !== hash || model.detail?.hash !== hash) return;
		want(asked.hash, null);
		void tick().then(() => {
			if (!container) return;
			container
				.querySelector(`[data-section="${asked.section}"]`)
				?.scrollIntoView?.({ block: 'start' });
			// Related takes focus when it mounts for this torrent, if the reader hasn't moved it.
			container.dataset.ask = asked.hash;
		});
	});

	// A different torrent in an open drawer (j/k) swaps in place; its title is announced once. The
	// first torrent of a session isn't: focus lands on its title, which the reader hears anyway.
	let announced = '';
	$effect(() => {
		const title = model.title;
		if (!open || !title || !model.hitDone || hash === openedWith || announced === hash) return;
		announced = hash ?? '';
		announce = m.detail_announce({ title });
	});

	// Back and "Back to Search" close like the drawer's own X: focus returns to the invoker.
	function back() {
		const target = focusTarget();
		closeDetail();
		if (target?.isConnected) target.focus();
	}

	// In flow: the width the viewer chose, up to the most that leaves the results
	// --results-min-width (the Drawer's maxWidth below), but never under the drawer's own minimum:
	// there the results give way instead, down to their floor. The Drawer clamps to that maximum,
	// so a narrow window never rewrites the stored width. Overlays use their tokens; full screen
	// takes the container.
	const width = $derived(
		mode === 'full'
			? 100_000
			: mode === 'narrow'
				? tokenPx('--drawer-overlay-width-narrow', 480)
				: mode === 'overlay'
					? undefined
					: stored
	);
</script>

<div bind:this={container} class="ls-detail-host" data-mode={mode}>
	{#key session}
		<Drawer
			{open}
			title={showBidi(model.title) || m.torrent()}
			closeLabel={m.detail_close()}
			resizeLabel={m.detail_resize()}
			{width}
			minWidth={mode === 'full' ? 0 : undefined}
			maxWidth={mode === 'full'
				? 100_000
				: mode === 'inline'
					? Math.min(
							tokenPx('--drawer-max-width', 640),
							Math.max(drawerMin, room - tokenPx('--results-min-width', 560))
						)
					: undefined}
			onWidthChange={mode === 'inline' ? saveWidth : undefined}
			onClose={closeDetail}
			returnFocus={focusTarget}
		>
			<!-- Under the title, in the DOM as well as on screen: the title, then the actions. -->
			<div class="ls-detail-row" data-testid="detail-actions">
				{#if mode === 'full'}<Button dense onclick={back}>{m.detail_back()}</Button>{/if}
				<DetailActions detail={model.detail} mode="drawer" />
			</div>
			<DetailView {model} mode="drawer" onBack={back} />
		</Drawer>
	{/key}
	<div class="sr-only" aria-live="polite" data-testid="detail-announce">{open ? announce : ''}</div>
</div>
