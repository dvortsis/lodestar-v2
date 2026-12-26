<script lang="ts">
	import { PAGE_BODY, PAGE_FRAME } from '$lib/ui/layout/classes';
	import type { Snippet } from 'svelte';
	import { onMount, setContext } from 'svelte';
	import { afterNavigate } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import { withDensity, type Route } from '$lib/shell/nav';
	import NavIcon from './NavIcon.svelte';
	import { groups, hiddenNow, screens } from './screens';
	import type { Component } from 'svelte';
	let { children }: { children: Snippet } = $props();
	let query = $state('');
	let input = $state<HTMLInputElement>();
	let icons = $state.raw<Record<string, Component>>();
	// Screens that can't act in this run (screens.ts `isHidden`), once find-keys has read `/system`.
	let hidden = $state.raw<readonly string[]>(hiddenNow());
	// Settings search (find.ts, FindPanel.svelte) loads the first time the box is focused, and with
	// it the `/` key; until then, and if it fails to load, the screen list stays as it is.
	let Panel = $state.raw<
		Component<{
			input: HTMLInputElement;
			query: string;
			clear: () => void;
			hidden: readonly string[];
		}>
	>();
	let lazy: Promise<typeof import('./find-keys')> | undefined;
	function ask() {
		void lazy
			?.then((mod) => mod.loadPanel())
			.then(
				(mod) => (Panel = mod.default),
				() => {}
			);
	}
	onMount(() => {
		let off: (() => void) | undefined;
		let live = true;
		void (lazy = import('./find-keys')).then(
			(mod) => {
				if (!live) return;
				icons = mod.NAV_ICONS;
				follow = mod.showCurrent;
				void mod.checkAvailable().then((ids) => {
					if (live) hidden = ids;
				});
				off = mod.registerFindKey(() => input);
			},
			() => {}
		);
		return () => {
			live = false;
			off?.();
		};
	});
	afterNavigate(({ type }) => {
		const y = scrollY;
		void lazy?.then(
			(mod) => mod.arrive(type === 'enter', y),
			() => {}
		);
	});
	const overview = $derived(page.url.pathname.replace(/\/$/, '') === '/settings');
	const finding = $derived(Panel !== undefined && query.trim() !== '');
	// From 1024 px the list scrolls in its own box, at the current screen's item (find-keys.ts).
	let list = $state<HTMLElement>();
	let follow = $state.raw<typeof import('./find-keys').showCurrent>();
	$effect(() => {
		void [page.params.section, hidden, finding];
		return follow?.(list);
	});
	const href = (path: string) => resolve(withDensity(path, page.url.searchParams) as Route);
	// Below 1024 px the Overview lists the screens after Needs attention and Start here (§10.10.2): it
	// renders this navigation there, and the aside's copy shows from 1024 px only.
	setContext('settings-nav', nav);
</script>

{#snippet nav()}
	{#if !finding}
		<nav class="flex flex-col gap-6" aria-label={m.settings_shell_navigation()}>
			{#each groups as group (group.id)}
				{@const members = screens.filter((s) => s.group === group.id && !hidden.includes(s.id))}
				{#if members.length}
					<div class="flex flex-col gap-2">
						<h2 class="text-small text-muted-text">{group.label()}</h2>
						{#each members as screen (screen.id)}
							<a
								class="settings-link ls-focus flex items-center gap-2 rounded-field px-3 py-2"
								href={href(`/settings/${screen.id}`)}
								aria-current={page.params.section === screen.id ? 'page' : undefined}
							>
								<NavIcon {screen} {icons} />{screen.title()}
							</a>
						{/each}
					</div>
				{/if}
			{/each}
		</nav>
	{/if}
{/snippet}

<div class={PAGE_FRAME} data-page-frame="">
	<div class={PAGE_BODY}>
		<div class="settings-shell grid gap-8 x-large:items-start">
			<!-- Below 1024 px the list shows on the Overview alone; a screen opens full width. -->
			<!-- `justify-start!`: a touch target centres its label; these line up with the box. -->
			<aside class="settings-navigation flex-col gap-6 x-large:flex {overview ? 'flex' : 'hidden'}">
				<a
					class="target ls-focus justify-start! text-title font-semibold"
					href={href('/settings')}
					aria-current={overview ? 'page' : undefined}>{m.settings_shell_title()}</a
				>
				<a
					class="link ls-focus target w-fit justify-start! text-small"
					href="{resolve('/help')}/settings">{m.help_link_settings()}</a
				>
				<label class="flex flex-col gap-2 text-small">
					{m.settings_shell_filter_sections()}
					<input
						class="input ls-focus w-full border-field-border"
						type="search"
						bind:value={query}
						bind:this={input}
						onfocus={ask}
					/>
				</label>
				<div class="settings-list" bind:this={list}>
					{#if Panel && input}
						<Panel {input} bind:query clear={() => (query = '')} {hidden} />
					{/if}
					<div class="hidden flex-col x-large:flex">{@render nav()}</div>
				</div>
			</aside>
			<div class="flex w-full max-w-(--manuscript-width) min-w-0 flex-col gap-6">
				{#if !overview}<a
						class="ls-focus target w-fit text-primary underline x-large:hidden"
						href={href('/settings')}>{m.settings_shell_back()}</a
					>{/if}
				{@render children()}
			</div>
		</div>
	</div>
</div>

<style>
	/* Long names and labels wrap rather than push the page wide, with larger text above all. */
	.settings-shell {
		overflow-wrap: break-word;
	}
	/* A locked field looks like one that can't be changed, and can still be read and copied. */
	.settings-shell :global(.ls-field [readonly]) {
		border-color: var(--color-base-300);
		background: var(--color-base-200);
		color: var(--color-muted-text);
	}
	.settings-shell :global(.btn) {
		max-width: 100%;
		min-height: min-content;
	}
	/* Under a finger the least height is the target's (app.css), so the height itself follows the text. */
	@media (pointer: coarse) {
		.settings-shell :global(.btn) {
			height: fit-content;
			min-height: var(--target-min);
		}
	}
	.settings-link[aria-current='page'] {
		background: var(--color-selected);
		font-weight: 600;
	}
	@media (min-width: 1024px) {
		.settings-shell {
			grid-template-columns: minmax(12rem, 16rem) minmax(0, 1fr);
		}
		.settings-navigation {
			position: sticky;
			top: calc(var(--spacing) * 6);
			/* `--above`: what is above it on the page (find-keys.ts); until then, the top bar. */
			max-height: max(20rem, calc(100dvh - var(--above, 81px) - var(--spacing) * 6));
		}
		/* A group's heading stays at the top while its screens scroll, so it shows there is more above. */
		.settings-list h2 {
			position: sticky;
			top: calc(var(--spacing) * -1);
			background: var(--color-base-200);
		}
		/* Items are beneath it (find-keys.ts). */
		.settings-list :global(h2[data-over]) {
			box-shadow: 0 var(--border) var(--color-base-300);
		}
		/* The room at its sides is for the focus rings, which the box would cut off. */
		.settings-list {
			min-height: 0;
			margin-inline: calc(var(--spacing) * -1);
			padding: var(--spacing);
			overflow-y: auto;
			overscroll-behavior: contain;
			/* Room for the group's heading above a link the focus goes to. */
			scroll-padding-top: calc(var(--text-small--line-height) + var(--spacing) * 3.5);
		}
	}
</style>
