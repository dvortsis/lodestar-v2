<script lang="ts">
	// The one question before Lodestar crawls (owner, 2026-12-26): does the person use a VPN? It comes
	// right after the admin password, before the wizard. Until it's answered the server contacts
	// nobody (`GET /crawler/start` `waiting`). "Not yet" leaves it so, and goes on to the wizard.
	// An interface chosen here applies at the next start, so Lodestar restarts once; where it can't
	// restart itself, the page says how, and nothing crawls meanwhile.
	import { onMount, tick, type Component } from 'svelte';
	import { resolve } from '$app/paths';
	import { api, ApiError } from '$lib/api/client';
	import type { components } from '$lib/api/schema';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Radio from '$lib/ui/fields/Radio.svelte';
	import type { Waiting } from '../restart/logic';
	import { VPN_GUIDE } from './guide';

	type Start = components['schemas']['CrawlStart'];
	type Found = Start['interfaces'][number];
	interface Props {
		/** What the server said; a new answer from it is written back. */
		start: Start;
		/** Crawling starts: go on. */
		started: () => void;
		/** "Not yet", or going on before the restart: nothing crawls, and this says why and how to end it. */
		later: (why: { kind: 'waiting' | 'restart'; text: string; label: string }) => void;
	}
	let { start = $bindable(), started, later }: Props = $props();

	const ANY = '';
	let yes = $state(false);
	let picked = $state<string>();
	let busy = $state<'answer' | 'again' | 'restart'>();
	let failed = $state(false);
	/** The server's own reason for refusing it, such as a name it can't use. */
	let why = $state('');
	/** The server didn't say whether it saved the answer. */
	let unknown = $state(false);
	let looked = $state(false);
	// Answered elsewhere meanwhile: the connection picked here isn't in use.
	let late = $state(false);
	const tunnels = $derived(start.interfaces.filter((i) => i.vpn));
	const others = $derived(start.interfaces.filter((i) => !i.vpn));

	// The restart that applies the answer: whether Lodestar can do it itself, and what the server says
	// when it can't, or couldn't.
	let byHand = $state(false);
	let reason = $state('');
	let Restarting = $state.raw<Component<Waiting>>();
	let restarting = $state.raw<Waiting>();

	const refused = (e: unknown) => e instanceof ApiError && e.status >= 400 && e.status < 500;
	async function run(what: 'answer' | 'again' | 'restart', go: () => Promise<void>) {
		if (busy) return;
		busy = what;
		failed = looked = unknown = false;
		try {
			await go();
		} catch (e) {
			late = e instanceof ApiError && e.code === 'already_answered';
			failed = !late;
			why = refused(e) ? (e as ApiError).message : '';
		} finally {
			busy = undefined;
		}
	}
	const send = (vpn: boolean) =>
		run('answer', async () => {
			const chosen = vpn && picked ? { interface: picked } : {};
			const post = () => api.post('/crawler/start', { body: { vpn, ...chosen } });
			const next = await post().catch(async (e: unknown) => {
				// Refused: nothing was saved. Else the reply was lost, and the server still ends what it
				// began: ask it what holds now.
				if (refused(e)) throw e;
				unknown = true;
				const now = await api.get('/crawler/start');
				unknown = false;
				if (now.waiting) throw e;
				// Closed, but maybe by another answer: the same one again says whether this connection
				// is in use.
				if (!vpn || !picked) return now;
				return post().catch((e2: unknown) => {
					unknown = true; // the first one may have been saved
					throw e2;
				});
			});
			if (next.restart_required) {
				await toRestart(next);
				await restart();
			} else started();
		});
	const again = () =>
		run('again', async () => {
			const next = await api.get('/crawler/start');
			// Answered in another tab meanwhile.
			if (!next.waiting && !next.restart_required) return started();
			start = next;
			if (picked && !next.interfaces.some((i) => i.name === picked)) picked = undefined;
			looked = true;
		});
	// After an answer from elsewhere: it may wait for its own restart.
	const goOn = () =>
		run('again', async () => {
			const next = await api.get('/crawler/start');
			if (!next.restart_required) return started();
			late = false;
			await toRestart(next);
			await canRestart();
		});
	async function restart() {
		reason = '';
		try {
			const system = await canRestart();
			if (byHand) return;
			// Fetched while the server is up: it shows while the server is away.
			const Page = (await import('../restart/RestartingPage.svelte')).default;
			const accepted = await api.post('/system/restart');
			Restarting = Page;
			restarting = {
				target: null,
				startedAt: system.started_at,
				estimateSeconds: accepted.estimated_seconds
			};
		} catch (e) {
			reason = e instanceof Error ? e.message : String(e);
		}
	}
	async function canRestart() {
		const system = await api.get('/system');
		byHand = !system.restart.available;
		reason = system.restart.hint ?? '';
		return system;
	}
	// Here again before the restart: say how, and start none unasked.
	onMount(() => {
		if (start.restart_required) void canRestart().catch(() => {});
	});

	const notNow = () =>
		later(
			start.restart_required
				? { kind: 'restart', text: m.wizard_hold_restart(), label: m.wizard_hold_how() }
				: { kind: 'waiting', text: m.wizard_hold_waiting(), label: m.wizard_hold_answer() }
		);

	let root = $state<HTMLElement>();
	async function choose(on: boolean) {
		yes = on;
		failed = false;
		await tick();
		root?.querySelector<HTMLElement>(on ? 'h2' : '[data-testid="vpn-yes"]')?.focus();
	}
	// The page changed under the button that was pressed: its heading says what's next.
	async function toRestart(next: Start) {
		start = next;
		await tick();
		root?.querySelector('h1')?.focus();
	}
</script>

{#snippet option(c: Found)}
	<Radio
		name="vpn-interface"
		value={c.name}
		bind:group={picked}
		label={c.address ? m.wizard_vpn_option({ name: c.name, address: c.address }) : c.name}
	/>
{/snippet}

<div
	bind:this={root}
	class="mx-auto flex max-w-xl flex-col gap-6 px-4 py-8 text-body"
	data-testid="vpn-question"
>
	<h1
		tabindex="-1"
		class="w-fit max-w-full text-display font-semibold text-base-content outline-none"
	>
		{start.restart_required ? m.wizard_vpn_restart_title() : m.wizard_vpn_title()}
	</h1>
	{#if start.restart_required}
		<p>{m.wizard_vpn_restart()}</p>
		{#if byHand}<p class="font-semibold">{m.wizard_vpn_restart_by_hand()}</p>{/if}
		{#if reason}<Banner kind={byHand ? 'info' : 'error'}>{reason}</Banner>{/if}
	{:else}
		<div class="flex flex-col gap-3">
			<p>{m.wizard_vpn_why()}</p>
			<p class="font-semibold">{m.wizard_vpn_waits()}</p>
		</div>
	{/if}

	{#if yes && !start.restart_required}
		<section class="flex flex-col gap-4" aria-labelledby="vpn-how">
			<h2 id="vpn-how" tabindex="-1" class="w-fit max-w-full text-title font-semibold outline-none">
				{start.container ? m.wizard_vpn_container_title() : m.wizard_vpn_pick_title()}
			</h2>
			{#if start.container}
				<p>{m.wizard_vpn_container()}</p>
			{:else}
				<p>{m.wizard_vpn_pick()}</p>
				<div role="radiogroup" aria-labelledby="vpn-how" class="flex flex-col gap-3">
					{#each tunnels as c (c.name)}{@render option(c)}{:else}
						<p data-testid="vpn-none">
							{m.wizard_vpn_none()}
							{#if others.length}{m.wizard_vpn_none_others()}{/if}
						</p>
					{/each}
					<Radio
						name="vpn-interface"
						value={ANY}
						bind:group={picked}
						label={m.wizard_vpn_any()}
						aria-describedby="vpn-any-help"
					/>
					<p id="vpn-any-help" class="help text-small text-muted-text">
						{m.wizard_vpn_any_help()}
					</p>
					{#if others.length}
						<details>
							<summary class="cursor-pointer text-small">{m.wizard_vpn_others()}</summary>
							<div class="flex flex-col gap-3 mt-2">
								{#each others as c (c.name)}{@render option(c)}{/each}
							</div>
						</details>
					{/if}
				</div>
				<div class="flex flex-wrap items-center gap-3">
					<Button dense loading={busy === 'again'} onclick={again}>{m.wizard_vpn_again()}</Button>
					<span role="status" class="text-small">{looked ? m.wizard_vpn_looked() : ''}</span>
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
	{#if late}
		<Banner kind="warning">
			{m.wizard_vpn_late()}
			<a class="link ls-focus" href={resolve('/settings/[section]', { section: 'crawler' })}
				>{m.wizard_vpn_late_settings()}</a
			>
		</Banner>
	{/if}
	{#if failed}<Banner kind="error"
			>{unknown
				? m.wizard_vpn_unknown()
				: why
					? m.wizard_vpn_failed_why({ reason: why })
					: m.wizard_vpn_failed()}</Banner
		>{/if}

	<div class="flex flex-wrap items-center gap-3">
		{#if late}
			<Button loading={busy === 'again'} onclick={goOn} data-testid="vpn-on"
				>{m.wizard_continue()}</Button
			>
		{:else if start.restart_required}
			{#if !byHand}
				<Button
					variant="primary"
					loading={!!busy}
					onclick={() => run('restart', restart)}
					data-testid="vpn-restart">{m.wizard_vpn_restart_now()}</Button
				>
			{/if}
		{:else if yes}
			<Button onclick={() => choose(false)} disabled={!!busy}>{m.wizard_back()}</Button>
			<Button
				variant="primary"
				loading={busy === 'answer'}
				disabled={!start.container && picked === undefined}
				onclick={() => send(true)}
				data-testid="vpn-start">{m.wizard_vpn_start()}</Button
			>
		{:else}
			<Button onclick={() => choose(true)} data-testid="vpn-yes">{m.wizard_vpn_yes()}</Button>
			<Button loading={busy === 'answer'} onclick={() => send(false)} data-testid="vpn-no"
				>{m.wizard_vpn_no()}</Button
			>
		{/if}
		{#if !late}
			<Button variant="quiet" onclick={notNow} disabled={!!busy} data-testid="vpn-later"
				>{start.restart_required ? m.wizard_vpn_go_on() : m.wizard_vpn_later()}</Button
			>
		{/if}
	</div>
</div>

{#if Restarting && restarting}<Restarting {...restarting} />{/if}

<style>
	/* Under its option's words: past the radio button and the gap after it. */
	.help {
		padding-inline-start: calc(var(--spacing) * 8);
	}
</style>
