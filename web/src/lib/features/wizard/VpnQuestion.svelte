<script lang="ts">
	// The one question before Lodestar crawls (owner, 2026-12-26): does the person use a VPN? It comes
	// right after the admin password, before the wizard. Until it's answered the server contacts
	// nobody (`GET /crawler/start` `waiting`). "Not yet" leaves it so, and goes on to the wizard.
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Radio from '$lib/ui/fields/Radio.svelte';
	import { VPN_GUIDE } from './guide';

	interface Found {
		name: string;
		address: string | null;
		/** It looks like a VPN's: a tunnel, not a network card. */
		vpn: boolean;
	}
	interface Props {
		start: { container: boolean; interfaces: Found[] };
		/** Sends the answer; rejects when it wasn't taken. */
		answer: (vpn: boolean, name?: string) => Promise<void>;
		/** Reads the connections again. */
		again: () => Promise<void>;
		later: () => void;
	}
	let { start, answer, again, later }: Props = $props();

	const ANY = '';
	let yes = $state(false);
	let picked = $state<string>();
	let busy = $state<'answer' | 'again'>();
	let failed = $state(false);
	let heading = $state<HTMLElement>();
	const tunnels = $derived(start.interfaces.filter((i) => i.vpn));
	const others = $derived(start.interfaces.filter((i) => !i.vpn));

	async function run(what: 'answer' | 'again', go: () => Promise<void>) {
		if (busy) return;
		busy = what;
		failed = false;
		try {
			await go();
		} catch {
			failed = true;
		} finally {
			busy = undefined;
		}
	}
	const send = (vpn: boolean) => run('answer', () => answer(vpn, picked || undefined));
	$effect(() => {
		if (yes) heading?.focus();
	});
</script>

{#snippet option(c: Found)}
	<Radio
		name="vpn-interface"
		value={c.name}
		bind:group={picked}
		label={c.address ? m.wizard_vpn_option({ name: c.name, address: c.address }) : c.name}
	/>
{/snippet}

<div class="mx-auto flex max-w-xl flex-col gap-6 px-4 py-8 text-body" data-testid="vpn-question">
	<h1 class="w-fit max-w-full text-display font-semibold text-base-content outline-none">
		{m.wizard_vpn_title()}
	</h1>
	<div class="flex flex-col gap-3">
		<p>{m.wizard_vpn_why()}</p>
		<p class="font-semibold">{m.wizard_vpn_waits()}</p>
	</div>

	{#if yes}
		<section class="flex flex-col gap-4" aria-labelledby="vpn-how">
			<h2
				id="vpn-how"
				tabindex="-1"
				bind:this={heading}
				class="w-fit max-w-full text-title font-semibold outline-none"
			>
				{start.container ? m.wizard_vpn_container_title() : m.wizard_vpn_pick_title()}
			</h2>
			{#if start.container}
				<p>{m.wizard_vpn_container()}</p>
			{:else}
				<p>{m.wizard_vpn_pick()}</p>
				<div role="radiogroup" aria-labelledby="vpn-how" class="flex flex-col gap-3">
					{#each tunnels as c (c.name)}{@render option(c)}{:else}
						<p data-testid="vpn-none">{m.wizard_vpn_none()}</p>
					{/each}
					<Radio
						name="vpn-interface"
						value={ANY}
						bind:group={picked}
						label={m.wizard_vpn_any()}
						aria-describedby="vpn-any-help"
					/>
					<p id="vpn-any-help" class="ps-8 text-small text-muted-text">
						{m.wizard_vpn_any_help()}
					</p>
					{#if others.length}
						<details>
							<summary class="cursor-pointer text-small">{m.wizard_vpn_others()}</summary>
							<div class="flex flex-col gap-3 pt-3">
								{#each others as c (c.name)}{@render option(c)}{/each}
							</div>
						</details>
					{/if}
				</div>
				<div>
					<Button dense loading={busy === 'again'} onclick={() => run('again', again)}
						>{m.wizard_vpn_again()}</Button
					>
				</div>
			{/if}
			<!-- eslint-disable svelte/no-navigation-without-resolve -- an external https link to the user guide -->
			<p>
				<a class="link ls-focus" href={VPN_GUIDE} target="_blank" rel="noopener noreferrer"
					>{m.wizard_net_vpn_guide()}<span class="sr-only"> {m.wizard_new_tab()}</span></a
				>
			</p>
			<!-- eslint-enable svelte/no-navigation-without-resolve -->
		</section>
	{/if}
	{#if failed}<Banner kind="error">{m.wizard_vpn_failed()}</Banner>{/if}

	<div class="flex flex-wrap items-center gap-3">
		{#if yes}
			<Button onclick={() => (yes = false)} disabled={!!busy}>{m.wizard_back()}</Button>
			<Button
				variant="primary"
				loading={busy === 'answer'}
				disabled={!start.container && picked === undefined}
				onclick={() => send(true)}
				data-testid="vpn-start">{m.wizard_vpn_start()}</Button
			>
		{:else}
			<Button onclick={() => (yes = true)} data-testid="vpn-yes">{m.wizard_vpn_yes()}</Button>
			<Button loading={busy === 'answer'} onclick={() => send(false)} data-testid="vpn-no"
				>{m.wizard_vpn_no()}</Button
			>
		{/if}
		<Button variant="quiet" onclick={later} disabled={!!busy} data-testid="vpn-later"
			>{m.wizard_vpn_later()}</Button
		>
	</div>
</div>
