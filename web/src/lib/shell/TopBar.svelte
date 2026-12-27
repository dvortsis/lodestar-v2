<script lang="ts">
	// The top bar: the logo, the search field (on Search it's the query field itself, which the page
	// puts into `#query-slot`), the status widgets, the menu and what happened lately.
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import Icon from '$lib/kit/Icon.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Compass from './Compass.svelte';
	import { withDensity, type Route } from './nav';
	import { shell } from './shell-state.svelte';
	import { statusRef } from './status-ref.svelte';

	// As lib/keys formats it; that chunk is the whole registry, and this bar is on the first load.
	const mac = /mac|iphone|ipad/i.test(navigator.platform);
	const keys = mac ? '⌘K' : 'Ctrl+K';
	const onSearch = $derived(page.url.pathname === '/search' || 'detail' in page.state);
	let words = $state('');

	// The menu and the bell load with the first press or hover, never with the page.
	type Menus = typeof import('./TopMenus.svelte').default;
	let TopMenus = $state<Menus>();
	let first = $state<'menu' | 'activity'>();
	const load = () => import('./TopMenus.svelte').then((mod) => mod.default);
	async function open(which: 'menu' | 'activity') {
		first = which;
		TopMenus = await load().catch(() => undefined);
	}
</script>

<header class="top-bar">
	<button
		type="button"
		class="mobile-nav"
		id="menu-button"
		data-testid="menu-button"
		aria-label={shell.railOpen ? m.shell_menu_close() : m.shell_menu_open()}
		aria-expanded={shell.railOpen}
		onclick={() => (shell.railOpen = !shell.railOpen)}><Icon name="panelLeft" /></button
	>
	<a
		class="brand"
		href={resolve(withDensity('/home', page.url.searchParams) as Route)}
		aria-label={m.shell_home_label()}
		data-testid="brand"
	>
		<span class="brand-logo"><Compass class="look-mark" /><span>Lodestar</span></span>
		<span class="brand-mark"><Compass class="look-mark" /></span>
	</a>
	{#if onSearch}
		<div class="global-search" id="query-slot">
			<Icon name="search" size={18} />
			<button
				type="button"
				class="kbd-chip"
				aria-label="{m.shell_palette_open()} {keys}"
				aria-keyshortcuts={mac ? 'Meta+K' : 'Control+K'}
				data-testid="palette-button"
				onclick={() => (shell.paletteOpen = true)}><kbd>{keys}</kbd></button
			>
		</div>
	{:else}
		<form
			class="global-search"
			role="search"
			onsubmit={(e) => {
				e.preventDefault();
				// eslint-disable-next-line svelte/no-navigation-without-resolve -- resolve() plus the query
				void goto(`${resolve('/search')}?q=${encodeURIComponent(words.trim())}`);
			}}
		>
			<button type="submit" aria-label={m.shell_nav_search()}
				><Icon name="search" size={18} /></button
			>
			<input
				type="search"
				aria-label={m.shell_nav_search()}
				placeholder={m.look_search_placeholder()}
				bind:value={words}
			/>
			<button
				type="button"
				class="kbd-chip"
				aria-label="{m.shell_palette_open()} {keys}"
				aria-keyshortcuts={mac ? 'Meta+K' : 'Control+K'}
				data-testid="palette-button"
				onclick={() => (shell.paletteOpen = true)}><kbd>{keys}</kbd></button
			>
		</form>
	{/if}
	<span class="bar-art" aria-hidden="true"></span>
	<div class="status-widgets">
		{#if statusRef.Pill && statusRef.current}
			<statusRef.Pill status={statusRef.current} />
		{/if}
	</div>
	{#if TopMenus}
		<TopMenus {first} />
	{:else}
		<button
			type="button"
			class="session-button"
			data-testid="more-button"
			onpointerenter={() => void load().catch(() => {})}
			onclick={() => void open('menu')}
			><span class="k-avatar" aria-hidden="true"><Icon name="user" size={18} /></span><span
				class="utility-label">{m.look_menu()}</span
			><Icon name="chevronDown" size={16} /></button
		>
		<button
			type="button"
			class="icon-button activity-button"
			aria-label={m.look_recent()}
			onclick={() => void open('activity')}><Icon name="bell" /></button
		>
	{/if}
</header>
