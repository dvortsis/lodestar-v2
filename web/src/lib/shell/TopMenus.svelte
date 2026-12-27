<script lang="ts">
	// The top bar's two popovers. Lodestar has one administrator, so the menu says that and shows no
	// person. "Recent" lists the messages of this visit.
	import { onMount } from 'svelte';
	import { goto } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import Icon from '$lib/kit/Icon.svelte';
	import { signOut } from '$lib/features/auth/sign-out';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { recent } from '$lib/ui/feedback/toasts.svelte';
	import { MORE, withDensity, type Route } from './nav';
	import { shell } from './shell-state.svelte';

	let { first }: { first?: 'menu' | 'activity' } = $props();
	const id = $props.id();
	let menu: HTMLElement;
	let activity: HTMLElement;
	let seen = $state(0);
	const unread = $derived(recent.items.some((t) => t.id > seen));
	const time = $derived(new Intl.DateTimeFormat(currentLocale(), { timeStyle: 'short' }));

	onMount(() =>
		(first === 'menu' ? menu : first === 'activity' ? activity : undefined)?.showPopover()
	);

	function go(href: string) {
		menu.hidePopover();
		void goto(resolve(withDensity(href, page.url.searchParams) as Route));
	}
</script>

<button type="button" class="session-button" popovertarget="{id}-menu" data-testid="more-button"
	><span class="k-avatar" aria-hidden="true"><Icon name="user" size={18} /></span><span
		class="utility-label">{m.look_menu()}</span
	><Icon name="chevronDown" size={16} /></button
>
<section
	id="{id}-menu"
	popover="auto"
	class="panel header-popover session-popover"
	aria-label={m.look_menu()}
	bind:this={menu}
>
	<p class="popover-title"><Icon name="user" size={16} /> {m.look_menu_admin()}</p>
	<button type="button" onclick={() => go('/settings/appearance')}
		><Icon name="palette" size={16} /> {m.look_menu_appearance()}</button
	>
	<button type="button" onclick={() => (menu.hidePopover(), (shell.paletteOpen = true))}
		><Icon name="search" size={16} /> {m.shell_palette_open()}</button
	>
	<button type="button" onclick={() => go('/settings/keyboard')}
		><Icon name="keyboard" size={16} /> {m.look_menu_keys()}</button
	>
	{#each MORE as item (item.id)}
		<button type="button" onclick={() => go(item.href)}
			><Icon
				name={item.id === 'import' ? 'upload' : item.id === 'logs' ? 'fileText' : 'info'}
				size={16}
			/>
			{item.label()}</button
		>
	{/each}
	<button type="button" onclick={() => void signOut()}
		><Icon name="logOut" size={16} /> {m.auth_logout()}</button
	>
</section>
<button
	type="button"
	class="icon-button activity-button"
	popovertarget="{id}-recent"
	aria-label={unread ? m.look_recent_unread() : m.look_recent()}
	><Icon name="bell" />{#if unread}<span class="unread-dot"></span>{/if}</button
>
<section
	id="{id}-recent"
	popover="auto"
	class="panel header-popover activity-popover"
	aria-label={m.look_recent()}
	bind:this={activity}
	ontoggle={() => (seen = recent.items[0]?.id ?? 0)}
>
	<h2>{m.look_recent()}</h2>
	{#if recent.items.length}
		<ol>
			{#each recent.items as item (item.id)}<li>
					<span>{item.text}</span><time>{time.format(item.at)}</time>
				</li>{/each}
		</ol>
	{:else}<p>{m.look_recent_none()}</p>{/if}
</section>
