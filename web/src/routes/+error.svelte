<script lang="ts">
	// Kit loads this node with every route (it is the error boundary), so it stays small: the full
	// screen (illustrations included) is fetched only when something has failed. If that fetch fails
	// too (the usual reason to be here is that the server has gone), plain markup stands in for it.
	// It has messages of its own (shell_fallback_*): sharing the screen's would put them in a chunk of
	// their own, which is two more requests on every first load.
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { serverAnswers, watchServer, type Watch } from '$lib/shell/reach';

	let View = $state<typeof import('$lib/shell/ErrorView.svelte').default>();
	let failed = $state(false);
	void import('$lib/shell/ErrorView.svelte').then(
		(mod) => (View = mod.default),
		() => (failed = true)
	);

	const notFound = $derived(page.status === 404);

	// A 5xx may be the server failing, or nothing answering at all (the route's code or data could not
	// be fetched). Ask the server: only when the request itself fails is this a connection problem.
	// Then retry with backoff, and when it answers load the page that was asked for, at the same URL.
	// A server that answers keeps the error view, so a real failure can't loop. Kit reuses this node
	// from one error to the next, so the check runs again for every new error (status or address).
	let phase = $state<'probing' | 'offline' | 'ok'>('ok');
	let line = $state('');
	// null: it couldn't load.
	let Connection = $state<typeof import('$lib/shell/ConnectionView.svelte').default | null>();
	let watch: Watch | undefined;
	// The tab title while this page says something; the earlier one comes back when it goes.
	let before = '';
	let ours = '';
	const say = (title: string) => {
		before = document.title;
		document.title = ours = title;
	};
	// Only if nothing has set a title since (the next page may set its own).
	const unsay = () => {
		if (ours && document.title === ours) document.title = before;
		ours = '';
	};

	const seconds = (ms: number) =>
		new Intl.NumberFormat(currentLocale(), {
			style: 'unit',
			unit: 'second',
			unitDisplay: 'short'
		}).format(ms / 1000);

	$effect(() => {
		void page.url.href;
		if (page.status < 500) {
			phase = 'ok';
			// Now, not with the screen: kit announces the title as the navigation ends.
			if (notFound) say(m.shell_fallback_not_found_title());
			return unsay;
		}
		phase = 'probing';
		let gone = false;
		let late: ReturnType<typeof setTimeout> | undefined;
		void serverAnswers().then((up) => {
			if (gone) return;
			if (up) {
				phase = 'ok';
				return;
			}
			phase = 'offline';
			say(m.shell_fallback_offline_title());
			void import('$lib/shell/ConnectionView.svelte').then(
				// Too late once the plain markup stands in: the message isn't said twice.
				(mod) => Connection === undefined && (Connection = mod.default),
				() => (Connection = null) // the plain markup below stands in
			);
			// A server that hangs leaves the import open: don't wait for it with an empty page.
			late = setTimeout(() => (Connection ??= null), 1000);
			watch = watchServer({
				probe: () => serverAnswers(),
				// A route whose code failed to import stays failed for this page's lifetime, so a
				// client-side retry (goto) lands on the same error. One reload, at the same URL, only once
				// the server has answered: it cannot loop while it is down.
				onUp: () => location.reload(),
				// Only the waiting line is announced; while a probe is out the last line stays.
				onState: (state) => {
					if (state.phase === 'waiting')
						line = m.shell_state_offline_waiting({ time: seconds(state.delayMs) });
				}
			});
		});
		const online = () => watch?.retryNow();
		addEventListener('online', online);
		return () => {
			gone = true;
			clearTimeout(late);
			watch?.stop();
			watch = undefined;
			unsay();
			removeEventListener('online', online);
		};
	});
</script>

<!-- While the server is being asked: nothing, not an error screen that may turn out to be the
     connection one. The plain markup stands in for the screens, which look the same but for the art. -->
{#if phase === 'offline'}
	{#if Connection}
		<Connection kind="offline" status={line} onretry={() => watch?.retryNow()} />
	{:else if Connection === null}
		<section
			class="mx-auto grid max-w-4xl justify-items-center gap-4 p-6 text-center"
			data-testid="state-screen"
		>
			<h1 class="text-display font-semibold">{m.shell_fallback_offline_title()}</h1>
			<p role="alert" class="text-body-lg text-muted-text">{m.shell_fallback_offline_text()}</p>
			<button type="button" class="btn btn-primary" onclick={() => watch?.retryNow()}
				>{m.shell_fallback_retry()}</button
			>
			<p role="status" data-testid="offline-status" data-offline class="text-small text-muted-text">
				{line}
			</p>
		</section>
	{/if}
{:else if phase === 'ok'}
	{#if View}
		<View />
	{:else if failed}
		<section
			class="mx-auto grid max-w-4xl justify-items-center gap-4 p-6 text-center"
			data-testid="state-screen"
		>
			<h1 class="text-display font-semibold">
				{notFound ? m.shell_fallback_not_found_title() : m.shell_fallback_error_title()}
			</h1>
			{#if !notFound}
				<p class="text-small text-muted-text">
					{m.shell_fallback_error_code({ status: String(page.status) })}
				</p>
			{/if}
			<a href={resolve('/search')} class="btn btn-primary">{m.shell_fallback_home()}</a>
			{#if !notFound}
				<button type="button" class="btn" onclick={() => location.reload()}
					>{m.shell_fallback_retry()}</button
				>
			{/if}
		</section>
	{/if}
{/if}
