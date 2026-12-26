<script lang="ts">
	// The app frame (§10.3): the skip link, the main landmark, the connection states and, once the
	// page has painted, the chrome around it. Only this frame is on the critical path; the top bar,
	// event stream, palette and toaster (`Chrome.svelte`) load on the first interaction into a slot that
	// already has the bar's height, so nothing shifts (§10.1: LCP, CLS). The skip link and the
	// connection states are plain markup here, so they work before the chrome arrives and when the
	// server (and so every lazy chunk) is gone. The page is rendered once, here, and never remounted.
	import { onMount, tick, type Snippet } from 'svelte';
	import { afterNavigate } from '$app/navigation';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import { isBareRoute } from './chrome';
	import { shell } from './shell-state.svelte';
	import { statusRef } from './status-ref.svelte';

	let { children }: { children: Snippet } = $props();

	const bare = $derived(isBareRoute(page.url.pathname));
	let Chrome = $state<typeof import('./Chrome.svelte').default>();
	let later: Promise<typeof import('./later')> | undefined;
	const connection = $derived(bare ? 'ok' : (statusRef.current?.connection ?? 'ok'));
	const unreachable = $derived(connection === 'unreachable');

	// The top bar's slot. app.html paints a static bar before any script runs (#boot-header); it is
	// moved in here when the app mounts, and the rest of #boot goes, in the same task: one frame,
	// no shift. The chrome replaces it with the full bar a moment later.
	let slot = $state<HTMLElement>();
	// Key presses before the chrome's key listener attaches, kept (the latest 32) for it to hand to the
	// registry in order once its shortcuts exist (X-skip-results-flake). The chrome leaves out the
	// ones that mustn't run (typing, and keys the browser has already acted on): this file is on the
	// first load, so it only keeps them.
	const early: KeyboardEvent[] = [];
	let attached = false;
	onMount(() => {
		// The palette's modifier is Cmd on a Mac and Ctrl elsewhere (Ctrl+K in a Mac text field deletes
		// to the end of the line); the same rule as lib/keys/combo.ts.
		const mac = /mac|iphone|ipad/i.test(
			(navigator as Navigator & { userAgentData?: { platform?: string } }).userAgentData
				?.platform ?? navigator.platform
		);
		const first = (e: KeyboardEvent) => {
			if (attached) return removeEventListener('keydown', first, true);
			// Holding Ctrl or Shift is the start of a combo, not a key to replay.
			if (['Control', 'Shift', 'Alt', 'Meta', 'AltGraph'].includes(e.key)) return;
			// The palette key is taken here, not left to the registry that is still loading: by then
			// the browser has already used Ctrl/Cmd+K itself (the address bar).
			if (!bare && (mac ? e.metaKey : e.ctrlKey) && e.key.toLowerCase() === 'k') {
				e.preventDefault();
				shell.paletteOpen = true;
			}
			if (early.push(e) > 32) early.shift();
		};
		addEventListener('keydown', first, { capture: true });
		return () => removeEventListener('keydown', first, true);
	});
	// Keyboard focus survives the swaps. A user who pressed Tab before the app loaded is on the static
	// skip link or a static bar link; both are replaced (by this frame's skip link at mount, by the
	// full bar when the chrome arrives) and kit resets focus to <body> after it hydrates. So focus
	// is remembered by identity (the skip link, or the data-testid the static and full bars share)
	// and put back on the new element, only while focus is still on <body>.
	let want: string | undefined;
	const SKIP = 'skip';
	function focusKey(el: Element | null): string | undefined {
		if (!(el instanceof HTMLElement)) return undefined;
		if (el.matches('#boot > a:first-child, a[href="#main"]')) return SKIP;
		if (el.closest('header')) return el.dataset.testid;
		return undefined;
	}
	function regain(last: boolean) {
		const key = want;
		if (!key) return;
		const active = document.activeElement;
		if (active && active !== document.body) {
			want = undefined;
			return;
		}
		const target =
			key === SKIP
				? document.querySelector<HTMLElement>('a[href="#main"]')
				: document.querySelector<HTMLElement>(`header [data-testid="${key}"]`);
		if (!target) return;
		// Kept after the first restore until kit's own reset has happened (`last`), so it can be redone.
		if (last) want = undefined;
		target.focus({ preventScroll: true });
	}
	onMount(() => {
		const header = document.getElementById('boot-header');
		const boot = document.getElementById('boot');
		want = focusKey(document.activeElement);
		// eslint-disable-next-line svelte/no-dom-manipulating -- adopts the static bar app.html painted
		if (header && slot) slot.replaceChildren(header);
		boot?.remove();
		void tick().then(() => regain(false));
	});
	afterNavigate((nav) => {
		if (nav.type === 'enter') setTimeout(() => regain(true));
	});

	onMount(() => {
		// The 401 redirect starts with the app, before any interaction: a signed-out visitor whose
		// first request fails goes to sign-in (or first-run setup) without touching the page. M-auth's
		// hook owns W5's single `onLoginRequired` slot.
		let gone = false;
		let uninstall: (() => void) | undefined;
		void (later = import('./later')).then(
			(mod) => {
				if (!gone) uninstall = mod.installAuthHandlers();
			},
			() => {}
		);
		return () => {
			gone = true;
			uninstall?.();
		};
	});

	/** A tap on the static bar's menu button. */
	const onMenu = (e?: Event) =>
		e?.type !== 'keydown' &&
		e?.target instanceof Element &&
		!!e.target.closest('#boot-header .x-large\\:hidden');

	// The chrome (full top bar, palette, toaster, stream) waits for the first interaction, or
	// CHROME_AFTER_MS, so the bare page's load never fetches it (§10.1: the 102,400-byte budget;
	// docs/decisions/2026-10-23-S-search-1.md). Until then the static bar from app.html, with its
	// real links, stays in the slot. Focus on <body> is not an interaction: kit puts it there.
	const ENGAGED = ['pointerdown', 'keydown', 'touchstart', 'focusin'] as const;
	const CHROME_AFTER_MS = 30_000;
	onMount(() => {
		const stop = () => {
			clearTimeout(timer);
			for (const e of ENGAGED) removeEventListener(e, go, true);
		};
		const go = (e?: Event) => {
			if (e?.type === 'focusin' && e.target === document.body) return;
			stop();
			// A tap on the static menu button (inert until now) opens the real one once it exists.
			const menu = onMenu(e);
			void import('./Chrome.svelte').then(
				async (mod) => {
					want = focusKey(document.activeElement) ?? want;
					Chrome = mod.default;
					await tick();
					regain(false);
					const button = document.getElementById('menu-button');
					if (menu && button?.getAttribute('aria-expanded') === 'false') button.click();
				},
				// The static bar stays, with its links. On a phone they're behind the menu, so a press
				// on that reloads the page (only a press, so it can't loop); offline, a line says so.
				() => {
					const again = () =>
						navigator.onLine
							? location.reload()
							: void later?.then(
									(mod) => slot && mod.headerFailed(slot),
									() => {}
								);
					addEventListener('click', (e) => onMenu(e) && again());
					if (menu) again();
				}
			);
		};
		const timer = setTimeout(go, CHROME_AFTER_MS);
		for (const e of ENGAGED) addEventListener(e, go, { capture: true, passive: true });
		return stop;
	});

	function skip(e: MouseEvent) {
		e.preventDefault();
		document.getElementById('main')?.focus();
	}
</script>

<div class="flex min-h-dvh flex-col bg-base-200 text-base-content">
	<a
		href="#main"
		onclick={skip}
		class="sr-only rounded-field bg-primary text-primary-content focus:not-sr-only focus:fixed focus:start-2 focus:top-2 focus:z-50 focus:px-4 focus:py-2 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary focus-visible:outline-solid"
		>{m.shell_skip_to_content()}</a
	>
	{#if Chrome}
		<Chrome {bare} {early} onkeys={() => (attached = true)} engaged />
	{:else if !bare}
		<!-- Holds the top bar's place (1 px border + 56 px) until it arrives. -->
		<div bind:this={slot}>
			<div class="border-b border-base-300 bg-base-100"><div class="min-h-14"></div></div>
		</div>
	{/if}
	<main id="main" tabindex="-1" class="flex flex-1 flex-col outline-none">
		{#if connection !== 'ok' && statusRef.Connection}
			<statusRef.Connection kind={connection} />
		{/if}
		<!-- Always mounted: hiding it keeps the page's state across a connection blip. -->
		<div class="flex flex-1 flex-col" hidden={unreachable}>
			{@render children()}
		</div>
	</main>
</div>
