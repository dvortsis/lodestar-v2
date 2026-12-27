<script lang="ts">
	// The details panel the search page mounts (§10.5; the new design's inspector). It shows while
	// `page.state.detail` is set, in the frame's own column: beside the page where there's room (from
	// 1440 px, or 1240 with the rail folded), over it from the side below that, and as a full screen with
	// Back on a phone. The browser's Back (popstate) clears the state and closes it.
	import { onMount, onDestroy, setContext, tick, untrack } from 'svelte';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Panel from '$lib/kit/search/Panel.svelte';
	import { portal } from '$lib/kit/portal';
	import { shell } from '$lib/shell/shell-state.svelte';
	import { showBidi } from '$lib/util/bidi';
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

	type Mode = 'beside' | 'over' | 'full';
	const queries = {
		wide: matchMedia('(min-width: 1440px)'),
		medium: matchMedia('(min-width: 1240px)'),
		phone: matchMedia('(max-width: 767px)')
	};
	const match = () => ({
		wide: queries.wide.matches,
		medium: queries.medium.matches,
		phone: queries.phone.matches
	});
	let fits = $state(match());
	const mode = $derived<Mode>(
		fits.phone ? 'full' : fits.wide || (fits.medium && shell.railCollapsed) ? 'beside' : 'over'
	);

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
		const update = () => (fits = match());
		const lists = Object.values(queries);
		lists.forEach((l) => l.addEventListener('change', update));
		return () => {
			lists.forEach((l) => l.removeEventListener('change', update));
			shell.panel = null;
		};
	});

	// The frame makes room for it (Shell.svelte).
	$effect.pre(() => {
		shell.panel = open && mode !== 'full' ? { mode, width: stored } : null;
	});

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
</script>

<div bind:this={container} class="ls-detail-host" data-mode={mode} use:portal={'#panel-slot'}>
	{#if open}
		{#key session}
			<Panel
				title={showBidi(model.title) || m.torrent()}
				closeLabel={m.detail_close()}
				resizeLabel={m.detail_resize()}
				beside={mode === 'beside'}
				onwidth={saveWidth}
				onclose={back}
				onleave={() => focusTarget()?.focus()}
			>
				<!-- Under the title, in the DOM as well as on screen: the title, then the actions. -->
				<div class="inspector-actions" data-testid="detail-actions">
					{#if mode === 'full'}<Button dense onclick={back}>{m.detail_back()}</Button>{/if}
					<DetailActions detail={model.detail} mode="drawer" />
				</div>
				<DetailView {model} mode="drawer" onBack={back} />
			</Panel>
		{/key}
	{/if}
	<div class="sr-only" aria-live="polite" data-testid="detail-announce">{open ? announce : ''}</div>
</div>
