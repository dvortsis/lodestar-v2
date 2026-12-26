<script lang="ts">
	import { tick } from 'svelte';
	// One companion: health, version, update notice, why it can't be set up here (in words), and
	// Set up / Update / Remove behind their confirmations. The server decides every one: a
	// refusal shows as a sentence and changes nothing.
	import { m } from '$lib/paraglide/messages.js';
	import { ApiError } from '$lib/api/client';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Badge from '$lib/ui/labels/Badge.svelte';
	import { opened } from '$lib/ui/part/opened';
	import { part } from '$lib/ui/part/part';
	import {
		failureWords,
		installWords,
		interfaceWords,
		isHealth,
		needsFreshOffer,
		prowlarrOnSocks,
		wordsFor
	} from './logic';
	import type { Companion, InstallOffer, RemovalPlan } from './logic';
	import type { CompanionsStore } from './store.svelte';

	let { store, c }: { store: CompanionsStore; c: Companion } = $props();

	let panel = $state<'logs' | 'credentials' | 'template' | 'route' | 'login' | null>(null);
	/** The route kind chosen in the editor and not saved yet (live SOCKS5 warnings). */
	let draft = $state<'' | 'direct' | 'socks5'>('');
	let offer = $state<InstallOffer | null>(null);
	let plan = $state<RemovalPlan | null>(null);
	let busy = $state<string | null>(null);
	let error = $state('');
	let dialogError = $state('');
	/** The install's failure, worded by the lazily loaded install dialog (CMP-02's field). */
	let installFail = $state<unknown>();
	/** The dialog was closed (Esc, Cancel) while its request was still running. */
	let closedWhileBusy = false;
	let note = $state('');
	let heading = $state<HTMLElement>();

	const health = $derived(isHealth(c.health) ? c.health : null);
	const follows = $derived(interfaceWords(c.interface));
	const installed = $derived(c.installed !== null);
	/** Held stopped below its confirmed sandbox level (X-companion-sandbox-start). */
	const held = $derived(installed && c.held === 'sandbox_level_dropped');
	const pasteOffered = $derived(!installed && c.refusal === 'guided_only');
	const hasCredentials = $derived(c.credentials.length > 0 || pasteOffered);
	/** Clears `what` after the exit animation, unless a newer one has replaced it by then. */
	const later = (clear: () => void, what: unknown) =>
		setTimeout(() => {
			if (what === offer || what === plan) clear();
		}, 400);
	// `draft` warns only while the editor is open, so closing it needs no reset.
	const toggle = (p: typeof panel) => (panel = panel === p ? null : p);
	// The route editor shows only while the row has a route and it's installed: a refreshed row
	// without one hides it, and its unsaved choice no longer warns.
	const routeOffered = $derived(c.egress !== null && installed);
	/** Prowlarr's saved route is SOCKS5, or SOCKS5 is chosen in its editor: warn, the server decides. */
	const socks = $derived(
		(c.id === 'prowlarr' || c.id === 'flaresolverr') && prowlarrOnSocks(store.items)
			? 'saved'
			: c.id === 'prowlarr' && routeOffered && panel === 'route' && draft === 'socks5'
				? 'draft'
				: null
	);
	// Route.svelte has already cleared the row's last refusal when this try began.
	async function panelSaved(text: string) {
		panel = null;
		note = text;
		// The Save button that opened the password dialog is gone: focus goes to the row's name.
		await tick();
		heading?.focus();
	}
	// A new try (empty text) or a refusal: an older note (a saved route, a restart) is out of date.
	function routeRefused(text: string) {
		error = text;
		note = '';
	}
	// The row lost its route (a refresh without one, or uninstalled): the editor's panel closes, so
	// it doesn't come back open when the route does.
	$effect(() => {
		if (!routeOffered && panel === 'route') panel = null;
	});

	async function openOffer() {
		busy = 'offer';
		error = note = dialogError = '';
		try {
			offer = await store.offer(c.id);
		} catch (e) {
			error = failureWords(e);
		} finally {
			busy = null;
		}
	}
	async function confirmInstall(downloads?: string, acceptUnsandboxed?: boolean) {
		if (!offer) return;
		busy = 'install';
		installFail = undefined;
		closedWhileBusy = false;
		try {
			await store.install(offer, downloads, acceptUnsandboxed);
			offer = null;
			// The button that opened the dialog may be gone now: focus goes to the row's name.
			await tick();
			heading?.focus();
		} catch (e) {
			installFail = e;
			// A closed dialog shows nothing: the row says it instead.
			// Unless it does already, as why this try's start failed.
			if (closedWhileBusy) {
				if (!(e instanceof ApiError && c.failure?.code === e.code)) error = await installWords(e);
			} else if (needsFreshOffer(e)) await refreshOffer();
		} finally {
			busy = null;
		}
	}
	/** The offer again, kept with the refusal so the fresh dialog says why too. */
	async function refreshOffer() {
		try {
			offer = await store.offer(c.id);
		} catch (e) {
			offer = null;
			error = failureWords(e);
		}
	}
	async function openRemoval() {
		busy = 'plan';
		error = note = dialogError = '';
		try {
			plan = await store.removalPlan(c.id);
		} catch (e) {
			error = failureWords(e);
		} finally {
			busy = null;
		}
	}
	async function confirmRemove() {
		busy = 'remove';
		dialogError = '';
		closedWhileBusy = false;
		try {
			await store.remove(c.id);
			plan = null;
			panel = null;
			await tick();
			heading?.focus();
		} catch (e) {
			dialogError = failureWords(e);
			// A closed dialog shows nothing: the row says it instead.
			if (closedWhileBusy) error = dialogError;
		} finally {
			busy = null;
		}
	}
	async function restart() {
		busy = 'restart';
		error = note = '';
		try {
			await store.restart(c.id);
			note = m.settings_companions_restarting();
		} catch (e) {
			error = failureWords(e);
		} finally {
			busy = null;
		}
	}
</script>

<li class="flex flex-col gap-3 border-b border-field-border py-4" data-companion={c.id}>
	<div class="flex flex-wrap items-center gap-2">
		<h3 class="text-body font-semibold" tabindex="-1" bind:this={heading}>{c.name}</h3>
		{#if health === 'healthy'}
			<Badge variant="success">{m.settings_companions_health_healthy()}</Badge>
		{:else if health === 'unhealthy'}
			<Badge variant="error">{m.settings_companions_health_unhealthy()}</Badge>
		{:else if health === 'unknown'}
			<Badge>{m.settings_companions_health_unknown()}</Badge>
		{:else}
			<Badge>{m.settings_companions_health_none()}</Badge>
		{/if}
		{#if c.opt_in}<Badge>{m.settings_companions_opt_in()}</Badge>{/if}
	</div>
	<p class="text-small text-muted-text">
		{installed
			? m.settings_companions_installed({ version: c.installed ?? '' })
			: m.settings_companions_not_installed()}
		· {m.settings_companions_licence({ licence: c.licence })}
	</p>
	{#if c.available}
		<p class="text-small" data-update-notice>
			{installed
				? m.settings_companions_update_available({ version: c.available })
				: m.settings_companions_install_available({ version: c.available })}
		</p>
	{/if}
	{#if c.refusal}
		<p class="text-small text-muted-text" data-refusal>{wordsFor(c.refusal)}</p>
	{/if}
	{#if follows}
		<p class="text-small text-muted-text" data-interface={c.interface}>{follows}</p>
	{/if}
	{#if installed && c.sandbox && c.sandbox.level !== 'full'}
		<p class="text-small" data-testid="row-sandbox" data-sandbox-level={c.sandbox.level}>
			{m.settings_companions_row_sandbox({
				level:
					c.sandbox.level === 'none'
						? m.settings_companions_sandbox_none()
						: m.settings_companions_sandbox_partial()
			})}
		</p>
	{/if}
	{#if c.added}
		{#await part(import('./Added.svelte')) then Added}
			<Added {store} {c} ondone={panelSaved} />
		{/await}
	{/if}
	{#if c.login || c.failure || c.sign_in_as}
		{#await part(import('./Login.svelte')) then Login}
			<Login {c} />
		{/await}
	{/if}

	{#if held && c.sandbox}
		<!-- Held below its confirmed sandbox level: loads only for such a row. -->
		{#await import('./Held.svelte') then { default: Held }}
			<Held
				{store}
				{c}
				now={c.sandbox.level}
				onstarted={() => {
					error = '';
					note = m.settings_companions_restarting();
				}}
			/>
		{:catch}
			<!-- Its panel didn't load: the row still says why it isn't running. -->
			<Banner kind="warning">{m.settings_companions_held_title()}</Banner>
		{/await}
	{/if}

	{#if socks}
		<Banner
			kind="warning"
			title={socks === 'saved'
				? m.settings_companions_socks_title()
				: m.settings_companions_socks_title_draft()}
		>
			<ul class="list-disc ps-4" data-socks-warnings={socks}>
				{#if c.id === 'prowlarr'}<li>{m.settings_companions_socks_email()}</li>{/if}
				<li>{m.settings_companions_socks_flaresolverr()}</li>
				{#if c.id === 'prowlarr'}<li>{m.settings_companions_socks_indexer_proxies()}</li>{/if}
			</ul>
		</Banner>
	{/if}

	<div class="flex flex-wrap gap-2">
		{#if c.available}
			<Button variant="primary" dense loading={busy === 'offer'} onclick={openOffer}>
				{installed ? m.settings_companions_update() : m.settings_companions_setup()}
			</Button>
		{/if}
		{#if installed && !held}
			<!-- Held below its sandbox level, the panel's Start at this level replaces Restart. -->
			<Button dense loading={busy === 'restart'} onclick={restart}
				>{m.settings_companions_restart()}</Button
			>
		{/if}
		{#if installed || c.failure}
			<!-- What an install that was undone said is kept too. -->
			<Button dense aria-expanded={panel === 'logs'} onclick={() => toggle('logs')}
				>{m.settings_companions_logs()}</Button
			>
		{/if}
		{#if installed}
			<Button dense variant="danger" loading={busy === 'plan'} onclick={openRemoval}
				>{m.settings_companions_remove()}</Button
			>
		{/if}
		{#if routeOffered}
			<Button dense aria-expanded={panel === 'route'} onclick={() => toggle('route')}>
				{m.settings_companions_route_change()}
			</Button>
		{/if}
		{#if installed && c.login && !c.login.user}
			<Button dense aria-expanded={panel === 'login'} onclick={() => toggle('login')}>
				{m.settings_companions_own_button()}
			</Button>
		{/if}
		{#if hasCredentials}
			<Button dense aria-expanded={panel === 'credentials'} onclick={() => toggle('credentials')}>
				{m.settings_companions_credentials()}
			</Button>
		{/if}
		{#if c.templates.length > 0}
			<Button dense aria-expanded={panel === 'template'} onclick={() => toggle('template')}>
				{m.settings_companions_templates()}
			</Button>
		{/if}
	</div>
	{#if error}<Banner kind="error">{error}</Banner>{/if}
	{#if note}<Banner kind="info">{note}</Banner>{/if}

	{#if panel === 'logs'}{#await part(import('./Logs.svelte')) then Logs}<Logs
				{store}
				id={c.id}
			/>{/await}{/if}
	{#if panel === 'route' && routeOffered}
		{#await part(import('./Route.svelte')) then Route}
			<Route {store} {c} bind:draft ondone={panelSaved} onrefused={routeRefused} />
		{/await}
	{/if}
	{#if panel === 'login' && installed && c.login && !c.login.user}
		{#await part(import('./OwnLogin.svelte')) then OwnLogin}
			<OwnLogin {store} {c} ondone={panelSaved} />
		{/await}
	{/if}
	{#if panel === 'credentials'}
		{#await part(import('./Credentials.svelte')) then Credentials}
			<Credentials {store} id={c.id} name={c.name} fields={c.credentials} {pasteOffered} />
		{/await}
	{/if}
	{#if panel === 'template'}{#await part(import('./Templates.svelte')) then Templates}<Templates
				{store}
				id={c.id}
				kinds={c.templates}
			/>{/await}{/if}
</li>

<!-- The dialogs load on first use (their own budget line). A closed one stays mounted for its
     exit animation, then goes (as `ask()` does). -->
{#key offer}
	{#if offer}
		{#await opened(import('./InstallDialog.svelte'), () => (offer = null)) then InstallDialog}
			<InstallDialog
				{offer}
				runs={c.runs}
				refusal={c.refusal}
				busy={busy === 'install'}
				error={installFail}
				onconfirm={confirmInstall}
				onclose={() => {
					closedWhileBusy = busy === 'install';
					later(() => (offer = null), offer);
				}}
			/>
		{/await}
	{/if}
{/key}
{#key plan}
	{#if plan}
		{#await opened(import('./RemoveDialog.svelte'), () => (plan = null)) then RemoveDialog}
			<RemoveDialog
				name={c.name}
				{plan}
				busy={busy === 'remove'}
				error={dialogError}
				onconfirm={confirmRemove}
				onclose={() => {
					closedWhileBusy = busy === 'remove';
					later(() => (plan = null), plan);
				}}
			/>
		{/await}
	{/if}
{/key}
