<script lang="ts">
	import { onMount, tick, type ComponentProps } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import WizardPage from '../wizard/WizardPage.svelte';
	import { api } from '$lib/api/client';
	import type { components } from '$lib/api/schema';
	import { events } from '$lib/state/events.svelte';
	import { checkAuth } from './gate';
	import { currentSession } from './session.svelte';
	import { safeNext } from './next';
	import { toLoginFrom, toNext, toSetup } from './nav';

	// The first crawl's question ("Do you use a VPN?") comes before the wizard while the server waits
	// for its answer, or for the restart that applies it. Its code loads only then.
	type Start = components['schemas']['CrawlStart'];
	let Question = $state.raw<typeof import('../wizard/VpnQuestion.svelte').default>();
	let start = $state.raw<Start>();
	let asking = $state(false);
	let hold = $state.raw<ComponentProps<typeof WizardPage>['hold']>();
	let ready = $state(false);
	let failed = $state(false);
	let container = $state<HTMLElement>();
	let live = false;
	const signedIn = $derived(ready && currentSession() === 'signed_in');

	function isIdle() {
		const active = document.activeElement;
		return !active || active === document.body || active.id === 'main';
	}

	async function fail() {
		failed = true;
		await tick();
		if (live && isIdle()) container?.querySelector<HTMLElement>('button')?.focus();
	}

	async function check() {
		failed = false;
		ready = false;
		const status = await checkAuth();
		if (!live) return;
		if (!status) return fail();
		if (status.setup_required) return toSetup();
		// Signed out, or the Legal Notice is pending: the sign-in page handles both and returns here.
		if (!status.logged_in || status.notice_required)
			return toLoginFrom(`/welcome${location.search}`);
		// The step list is a row of text that reflows when Atkinson replaces the fallback face, which
		// is a layout shift. The wizard shows once the font is in (or after 2 s: it must not wait on a
		// font that never comes).
		await Promise.race([
			document.fonts?.load("600 14px 'Atkinson Hyperlegible Next'"),
			new Promise((done) => setTimeout(done, 2000))
		]).catch(() => {});
		// Never past the question because it couldn't be read: nothing would crawl, unexplained.
		try {
			start = await api.get('/crawler/start');
			asking = start.waiting || start.restart_required;
			if (asking) Question = (await import('../wizard/VpnQuestion.svelte')).default;
		} catch {
			return live ? fail() : undefined;
		}
		if (asking) hold = undefined;
		else if (next) return leave();
		else await look();
		if (!live) return;
		ready = true;
		await focusHeading();
	}
	async function focusHeading() {
		await tick();
		if (!live) return;
		// Async auth must not steal focus from a control the visitor already chose.
		if (isIdle()) {
			const heading = container?.querySelector('h1');
			heading?.setAttribute('tabindex', '-1');
			heading?.focus();
		}
	}

	// Where the person was going when they were asked (a sign-in, or a notice's Answer); the first
	// setup has none, and goes on to the wizard.
	const asked = new URLSearchParams(location.search).get('next');
	const next =
		asked && !asked.startsWith('/welcome') ? safeNext(asked, location.origin) : undefined;
	const leave = () => (live ? toNext(next!) : undefined);

	/** The answer took: crawling starts. */
	async function started() {
		if (next) return leave();
		await look();
		asking = false;
		await focusHeading();
	}
	/** Not now: nothing crawls, and the wizard says so. It's asked again at the next sign-in. */
	async function later() {
		if (next) return leave();
		const waiting = start?.waiting;
		hold = {
			kind: waiting ? 'waiting' : 'restart',
			text: waiting ? m.wizard_hold_waiting() : m.wizard_hold_restart(),
			act: {
				label: waiting ? m.wizard_hold_answer() : m.wizard_hold_how(),
				go: () => {
					asking = true;
					void focusHeading();
				}
			}
		};
		asking = false;
		await focusHeading();
	}
	/** An interface that isn't there keeps the crawl stopped after the restart: the wizard says why. */
	async function look() {
		const crawler = await api.get('/crawler').catch(() => undefined);
		const text =
			crawler?.state === 'vpn_down'
				? await import('../insights/overview/vpn').then(
						(v) => v.vpnDownText(crawler),
						() => m.shell_status_vpn_down_help()
					)
				: null;
		hold = text ? { kind: 'vpn_down', text } : undefined;
	}
	// The VPN came back, or went: ask again.
	const watch = () =>
		events.on('crawler', (d) => {
			if (ready && !asking && !d.waiting && !!d.vpn_down !== (hold?.kind === 'vpn_down'))
				void look();
		});

	onMount(() => {
		live = true;
		void check();
		const unwatch = watch();
		return () => {
			live = false;
			unwatch();
		};
	});
</script>

<div bind:this={container}>
	{#if signedIn && asking && Question && start}
		<Question bind:start {started} {later} />
	{:else if signedIn}
		<WizardPage {hold} />
	{:else}
		<div class="mx-auto flex max-w-xl flex-col gap-4 px-4 py-8">
			<h1 class="w-fit max-w-full text-display font-semibold text-base-content">
				{m.auth_checking()}
			</h1>
			{#if failed}
				<Banner kind="error">{m.auth_error_network()}</Banner>
				<Button onclick={() => void check()}>{m.auth_welcome_retry()}</Button>
			{/if}
		</div>
	{/if}
</div>
