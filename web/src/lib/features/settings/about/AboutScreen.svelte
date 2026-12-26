<script lang="ts">
	// Settings → About (§10.10.13): first what this is, which version, where the project lives and how
	// to support it; then updates, help, privacy and the legal parts; last the technical details, folded.
	// One GET /system feeds nearly all of it; the update summary reads GET /updates (the full screen is
	// Settings → Updates). The diagnostics and the licence list are their own parts, loaded when opened.
	import { onMount, tick, untrack, type Component } from 'svelte';
	import ExternalIcon from './ExternalIcon.svelte';
	import { resolve } from '$app/paths';
	import { afterNavigate } from '$app/navigation';
	import { api, isAbort } from '$lib/api/client';
	import type { components } from '$lib/api/schema';
	import { logos } from '$lib/brand/scenes.generated';
	import { formatBytes, formatCount, formatDate, formatDateTime } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { PAGE_H1 } from '$lib/ui/layout/classes';
	import { copyText } from '$lib/util/clipboard';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import { FOCUS_RING } from '$lib/ui/classes';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import RelativeTime from '$lib/ui/labels/RelativeTime.svelte';
	import { screens } from '../shell/screens';
	import {
		httpsUrl,
		isStale,
		links,
		ownBuild,
		showUiBuild,
		SUPPORT,
		shortCommit,
		UI_BUILD as uiBuild,
		versionText,
		type System
	} from './logic';

	type Updates = components['schemas']['UpdatesStatus'];

	const locale = $derived(currentLocale());
	let info = $state.raw<System>();
	let failed = $state(false);
	let attempt = $state(0);
	let updates = $state.raw<Updates>();
	let updatesFailed = $state(false);
	let checking = $state(false);
	let checkFailed = $state(false);
	let copied = $state<'copied' | 'manual'>();
	let Diagnostics = $state.raw<Component<{ info: System; uiBuild: string; report: boolean }>>();
	let Licences = $state.raw<Component>();
	let Legal = $state.raw<Component>();
	let reporting = $state(false);
	let partFailed = $state<'diagnostics' | 'licences' | 'legal'>();

	$effect(() => {
		void attempt;
		let live = true;
		failed = false;
		api.get('/system').then(
			(s) => live && (info = s),
			(e) => live && !isAbort(e) && (failed = true)
		);
		api.get('/updates').then(
			(u) => live && ((updates = u), (updatesFailed = false)),
			(e) => live && !isAbort(e) && (updatesFailed = true)
		);
		return () => (live = false);
	});

	// The lockup follows the theme's mode (set on <html> by the theme switcher).
	let dark = $state(false);
	onMount(() => (dark = document.documentElement.style.colorScheme === 'dark'));
	const logo = $derived(
		logos.find((l) => l.id === 'horizontal' && l.mode === (dark ? 'dark' : 'light'))!
	);

	// A link to a Settings screen only while that screen exists (Updates is a later slice).
	const known = new Set(screens.map((s) => s.id));
	const stale = $derived(isStale(uiBuild, info?.build.ui_build_id));
	const link = $derived(info ? links(info) : null);
	const fmtBytes = (n: number | null) => formatBytes(n, locale);
	const channel = $derived(
		info
			? {
					stable: m.settings_about_channel_stable,
					beta: m.settings_about_channel_beta,
					nightly: m.settings_about_channel_nightly,
					dev: m.settings_about_channel_dev
				}[info.channel]()
			: ''
	);
	const deployment = $derived(
		info
			? (
					{
						docker: m.settings_about_deployment_docker,
						unraid: m.settings_about_deployment_unraid,
						windows_service: m.settings_about_deployment_windows_service,
						windows_portable: m.settings_about_deployment_windows_portable,
						systemd: m.settings_about_deployment_systemd,
						tarball: m.settings_about_deployment_tarball,
						unknown: m.settings_about_deployment_unknown
					} as const
				)[info.deployment.kind]()
			: ''
	);
	const connLabels = {
		dht: m.settings_about_conn_dht,
		trackers: m.settings_about_conn_trackers,
		sources: m.settings_about_conn_sources,
		blocklist_subscriptions: m.settings_about_conn_blocklist_subscriptions,
		integrations: m.settings_about_conn_integrations,
		updates: m.settings_about_conn_updates,
		companions: m.settings_about_conn_companions,
		workers: m.settings_about_conn_workers
	};
	type Connection = System['connections'][number];
	const stateLabels = {
		on: m.settings_about_state_on,
		paused: m.settings_about_state_paused,
		waiting: m.settings_about_state_waiting,
		off: m.settings_about_state_off
	};
	/** What a row says after its name: its state, how many, and what the state alone would hide. */
	function connText(c: Connection): string {
		const count = c.count ? { count: formatCount(c.count, locale) } : undefined;
		return [
			c.state
				? stateLabels[c.state]()
				: c.kind === 'updates'
					? m.settings_about_state_no_updates()
					: m.settings_about_state_unknown(),
			count &&
				(c.kind === 'integrations'
					? m.settings_about_conn_set_up
					: c.kind === 'companions'
						? m.settings_about_conn_installed
						: c.kind === 'workers'
							? m.settings_about_conn_joined
							: m.settings_about_conn_count)(count),
			c.added && m.settings_about_conn_added({ count: formatCount(c.added, locale) }),
			c.kind === 'dht' && c.state === 'paused' && m.settings_about_conn_dht_paused(),
			c.kind === 'workers' && c.state === 'on' && !count && m.settings_about_conn_none_joined(),
			c.kind === 'companions' && c.state === 'on' && m.settings_about_conn_companions_own()
		]
			.filter(Boolean)
			.join(' · ');
	}

	async function copyVersion() {
		if (!info) return;
		copied = await copyText(versionText(info, uiBuild));
		// "Select the text": the details it's made of are folded.
		if (copied === 'manual') unfold('about-build');
	}
	async function check() {
		checking = true;
		checkFailed = false;
		try {
			updates = await api.post('/updates/check');
			updatesFailed = false;
		} catch (e) {
			if (!isAbort(e)) checkFailed = true;
		} finally {
			checking = false;
		}
	}
	async function openDiagnostics() {
		partFailed = undefined;
		try {
			Diagnostics = (await import('./Diagnostics.svelte')).default;
		} catch {
			partFailed = 'diagnostics';
		}
	}
	/** "Report a problem" among the first links: opens the text that would be sent, further down. */
	async function report() {
		reporting = true;
		if (!Diagnostics) await openDiagnostics();
		await tick();
		const heading = document.getElementById('about-diagnostics');
		heading?.scrollIntoView({ block: 'start' });
		heading?.focus({ preventScroll: true });
	}
	async function openLicences() {
		partFailed = undefined;
		try {
			Licences = (await import('./Licences.svelte')).default;
		} catch {
			partFailed = 'licences';
		}
	}
	async function openLegal() {
		partFailed = undefined;
		try {
			Legal = (await import('./Legal.svelte')).default;
		} catch {
			partFailed = 'legal';
		}
	}
	const newest = $derived(updates?.releases[0]);
	// A link to a folded part (the Settings search, a bookmark) opens it, each time it's followed. After
	// that the part is the reader's; only a failed copy opens one.
	const unfold = (id: string) => {
		const fold = document.getElementById(id)?.closest('details');
		if (fold) fold.open = true;
	};
	const arrive = () => unfold(location.hash.slice(1));
	afterNavigate(arrive);
	$effect(() => {
		if (info) untrack(arrive);
	});
	const SECTION = 'flex flex-col gap-3 border-t border-base-300 pt-6';
	const FOLD = 'ls-focus cursor-pointer py-3';
</script>

{#snippet ext(href: string, label: string)}
	<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- an external https link to the build's repository (logic.repoBase) -->
	<a class="target underline" {href} target="_blank" rel="noopener noreferrer"
		>{label}<ExternalIcon /><span class="sr-only"> {m.settings_about_new_tab()}</span></a
	>
{/snippet}
<!-- A time you can read without hovering: the relative time, then the date (the screen reader has it already, from RelativeTime). -->
{#snippet when(seconds: number, zone?: string)}
	<RelativeTime {seconds} timeZone={zone} /><span class="text-muted-text" aria-hidden="true"
		>{` · ${formatDateTime(seconds, locale, { timeZone: zone })}`}</span
	>
{/snippet}
<!-- A part whose code didn't load says so where it was asked for. -->
{#snippet failure(part: typeof partFailed, text: string)}
	{#if partFailed === part}<p role="alert" class="text-small text-error">{text}</p>{/if}
{/snippet}
{#snippet row(label: string, value: string | number | null | undefined)}
	{#if value !== null && value !== undefined && value !== ''}
		<div class="flex flex-wrap gap-2">
			<dt class="text-muted-text">{label}</dt>
			<dd class="min-w-0 break-words tabular-nums">{value}</dd>
		</div>
	{/if}
{/snippet}

<h1 id="about-title" tabindex="-1" class={PAGE_H1}>{m.settings_about_title()}</h1>
<header class="flex flex-col gap-2">
	<picture>
		<source type="image/avif" srcset={logo.src.avif} />
		<img
			src={logo.src.webp.split(' ')[0]}
			srcset={logo.src.webp}
			width={logo.width}
			height={logo.height}
			alt="Lodestar"
			class="h-auto max-w-full"
			style="width: {logo.width}px"
		/>
	</picture>
	<!-- The lockup above already prints the tagline; it stays for screen readers only. -->
	<p class="sr-only">{m.settings_about_tagline()}</p>
</header>

{#if stale}
	<Banner kind="warning"
		>{m.settings_about_stale()}{#snippet action()}<Button dense onclick={() => location.reload()}
				>{m.settings_about_reload()}</Button
			>{/snippet}</Banner
	>
{/if}

{#if failed}
	<Banner kind="error"
		>{m.settings_about_load_error({ id: uiBuild })}{#snippet action()}<Button
				dense
				onclick={() => attempt++}>{m.settings_about_retry()}</Button
			>{/snippet}</Banner
	>
	<p>{m.settings_about_what()}</p>
{:else if !info}
	<p>{m.settings_about_what()}</p>
	<p aria-busy="true" role="status">{m.settings_about_loading()}</p>
{:else}
	{@const b = info.build}
	{#if info.fixture}<Banner kind="info">{m.settings_about_fixture()}</Banner>{/if}

	<section aria-labelledby="about-version" class="flex flex-col gap-6">
		<div class="flex flex-col gap-2">
			<h2 id="about-version" class="text-title font-semibold wrap-anywhere">
				{m.settings_about_version({ version: info.version })}
			</h2>
			<div class="flex flex-wrap items-center gap-x-4 gap-y-2">
				<p class="text-muted-text">
					{channel}{#if b.date !== null}
						&nbsp;· {m.settings_about_released({ date: formatDate(b.date, locale) })}{/if}
				</p>
				<Button dense onclick={copyVersion}>{m.settings_about_copy_version()}</Button>
				<span role="status" class="text-small text-muted-text"
					>{copied === 'copied'
						? m.settings_about_copied()
						: copied
							? m.settings_about_copy_manual()
							: ''}</span
				>
			</div>
			<p>{m.settings_about_what()}</p>
		</div>
		{#if link}
			<ul class="flex flex-wrap gap-x-6 gap-y-2" aria-label={m.settings_about_links()}>
				<li>{@render ext(link.repo, m.settings_about_link_repo())}</li>
				<li>{@render ext(link.docs, m.settings_about_link_docs())}</li>
				<li>{@render ext(link.releases, m.settings_about_link_releases())}</li>
				<li>
					<button type="button" class="target ls-focus cursor-pointer underline" onclick={report}
						>{m.settings_about_problem()}</button
					>
				</li>
				<li>{@render ext(link.source, m.settings_about_link_source())}</li>
			</ul>
		{:else}
			<p class="text-muted-text">{m.settings_about_no_repo()}</p>
		{/if}
		{#if ownBuild(info.repository)}
			<div id="about-support" class="flex flex-wrap items-center gap-x-4 gap-y-2">
				<p class="text-muted-text">{m.settings_about_support()}</p>
				<!-- eslint-disable svelte/no-navigation-without-resolve -- an external https link, fixed in logic.ts -->
				<a
					class="btn btn-outline btn-sm border-field-border {FOCUS_RING}"
					href={SUPPORT}
					target="_blank"
					rel="noopener noreferrer"
					>{m.settings_about_support_open()}<ExternalIcon /><span class="sr-only">
						{m.settings_about_new_tab()}</span
					></a
				>
				<!-- eslint-enable svelte/no-navigation-without-resolve -->
			</div>
		{/if}
	</section>

	<section aria-labelledby="about-updates" class={SECTION}>
		<h2 id="about-updates" class="text-body-lg font-semibold">{m.settings_about_updates()}</h2>
		{#if updatesFailed}
			<p role="alert" class="text-error">{m.settings_about_updates_load_error()}</p>
		{:else if !updates}
			<p aria-busy="true" role="status">{m.settings_about_loading()}</p>
		{:else if updates.unavailable}
			<p>{m.settings_about_updates_unavailable()}</p>
		{:else}
			<p role="status">
				{#if updates.status.error}
					<span data-testid="about-check-error"
						>{m.settings_about_updates_error({ code: updates.status.error })}</span
					>
				{:else if newest}
					{m.settings_about_updates_available({ version: newest.version })}
					{#if httpsUrl(newest.notes_url)}{@render ext(
							httpsUrl(newest.notes_url)!,
							m.settings_about_notes()
						)}{/if}
				{:else if updates.status.checked_at}
					{m.settings_about_updates_latest()}
					{@render when(updates.status.checked_at)}
				{:else}
					{m.settings_about_updates_never()}
				{/if}
			</p>
		{/if}
		{#if checkFailed}<p role="alert" class="text-error">{m.settings_about_check_failed()}</p>{/if}
		<div class="flex flex-wrap items-center gap-3">
			{#if updates && !updates.unavailable}
				<Button loading={checking} onclick={check}
					>{checking ? m.settings_about_checking() : m.settings_about_check_now()}</Button
				>
			{/if}
			{#if known.has('updates')}
				<a class="target underline" href={resolve('/settings/[section]', { section: 'updates' })}
					>{m.settings_about_updates_settings()}</a
				>{/if}
		</div>
	</section>

	{#if link}
		<section aria-labelledby="about-help" class={SECTION}>
			<h2 id="about-help" class="text-body-lg font-semibold">{m.settings_about_help()}</h2>
			<ul class="flex flex-wrap gap-x-6 gap-y-2">
				<li>{@render ext(link.discussions, m.settings_about_link_discussions())}</li>
				<li>{@render ext(link.feature, m.settings_about_link_feature())}</li>
				<li>{@render ext(link.security, m.settings_about_link_security())}</li>
			</ul>
		</section>
	{/if}

	<section aria-labelledby="about-privacy" class={SECTION}>
		<h2 id="about-privacy" class="text-body-lg font-semibold">{m.settings_about_privacy()}</h2>
		<p class="text-muted-text">{m.settings_about_privacy_lead()}</p>
		<ul class="flex flex-col gap-1">
			{#each info.connections as c (c.kind)}
				<li>
					{#if known.has(c.settings)}<a
							class="target underline"
							href={resolve('/settings/[section]', { section: c.settings })}
							>{connLabels[c.kind]()}</a
						>{:else}{connLabels[c.kind]()}{/if}: {connText(
						c
					)}{#if c.last_checked_at !== null}{` · ${m.settings_about_conn_checked()} `}{@render when(
							c.last_checked_at
						)}{/if}
				</li>
			{/each}
		</ul>
	</section>

	<section aria-labelledby="about-diagnostics" class={SECTION}>
		<h2 id="about-diagnostics" tabindex="-1" class="text-body-lg font-semibold">
			{m.settings_about_diagnostics()}
		</h2>
		<p class="text-muted-text">{m.settings_about_diagnostics_lead()}</p>
		{#if Diagnostics}
			<Diagnostics {info} {uiBuild} bind:report={reporting} />
		{:else}
			<div><Button onclick={openDiagnostics}>{m.settings_about_diagnostics_show()}</Button></div>
		{/if}
		{@render failure('diagnostics', m.settings_about_diagnostics_error())}
	</section>

	<section aria-labelledby="about-legal" class={SECTION}>
		<h2 id="about-legal" class="text-body-lg font-semibold">{m.settings_about_legal()}</h2>
		<p class="text-muted-text">{m.settings_about_legal_lead()}</p>
		{#if Legal}
			<Legal />
		{:else}
			<div><Button onclick={openLegal}>{m.settings_about_legal_show()}</Button></div>
		{/if}
		{#if link}
			<p>
				{@render ext(
					`${link.repo}/blob/main/docs/legal/operator-guidance.md`,
					m.settings_about_legal_operators()
				)}
			</p>
		{/if}
		{@render failure('legal', m.settings_about_legal_error())}
	</section>

	<section aria-labelledby="about-licences" class={SECTION}>
		<h2 id="about-licences" class="text-body-lg font-semibold">{m.settings_about_licences()}</h2>
		<p class="break-words">{m.settings_about_licence_own()}</p>
		<ul class="text-small break-words text-muted-text">
			<li>{m.settings_about_credit_fonts()}</li>
			<li>{m.settings_about_credit_icons()}</li>
			<li>{m.settings_about_credit_brand()}</li>
		</ul>
		{#if Licences}
			<Licences />
		{:else}
			<div><Button onclick={openLicences}>{m.settings_about_licence_load()}</Button></div>
		{/if}
		{@render failure('licences', m.settings_about_licence_error())}
	</section>

	<section aria-labelledby="about-details" class={SECTION}>
		<h2 id="about-details" class="text-body-lg font-semibold">{m.settings_about_details()}</h2>
		{#if info.data.filesystem_warning}<Banner kind="warning">{info.data.filesystem_warning}</Banner
			>{/if}
		<div class="flex flex-col">
			<details>
				<summary class={FOLD}
					><h3 id="about-build" class="inline text-body font-semibold">
						{m.settings_about_build()}
					</h3></summary
				>
				<dl class="flex flex-col gap-1 pb-4">
					{#if b.commit}
						<div class="flex flex-wrap gap-2">
							<dt class="text-muted-text">{m.settings_about_commit()}</dt>
							<dd class="min-w-0">
								<Mono>
									{#if link?.commit}{@render ext(
											link.commit,
											shortCommit(b.commit) ?? ''
										)}{:else}{shortCommit(b.commit)}{/if}
								</Mono>
							</dd>
						</div>
					{/if}
					{@render row(
						m.settings_about_build_date(),
						b.date === null ? null : formatDateTime(b.date, locale)
					)}
					{@render row(m.settings_about_target(), b.target)}
					{@render row(m.settings_about_rust(), b.rustc)}
					{@render row(m.settings_about_ui_build(), showUiBuild(b.ui_build_id ?? uiBuild, info))}
				</dl>
			</details>
			<details class="border-t border-base-300">
				<summary class={FOLD}
					><h3 id="about-install" class="inline text-body font-semibold">
						{m.settings_about_install()}
					</h3></summary
				>
				<dl class="flex flex-col gap-1 pb-4">
					{@render row(m.settings_about_deployment(), deployment)}
					{@render row(
						m.settings_about_image(),
						[info.deployment.image_tag, info.deployment.image_digest].filter(Boolean).join(' @ ')
					)}
					{@render row(m.settings_about_os(), `${info.host.os} ${info.host.arch}`)}
					{@render row(
						m.settings_about_cpus(),
						info.host.cpus === null ? null : formatCount(info.host.cpus, locale)
					)}
					{@render row(
						m.settings_about_memory(),
						info.host.memory_bytes === null ? null : fmtBytes(info.host.memory_bytes)
					)}
					{@render row(m.settings_about_time_zone(), info.host.time_zone)}
					<div class="flex flex-wrap gap-2">
						<dt class="text-muted-text">{m.settings_about_started()}</dt>
						<dd>
							{@render when(info.started_at, info.host.time_zone ?? undefined)}
						</dd>
					</div>
					{@render row(m.settings_about_data_dir(), info.data.dir)}
					{@render row(
						m.settings_about_data_db(),
						info.data.database_bytes === null ? null : fmtBytes(info.data.database_bytes)
					)}
					{@render row(
						m.settings_about_data_index(),
						info.data.index_bytes === null ? null : fmtBytes(info.data.index_bytes)
					)}
					{@render row(
						m.settings_about_data_cold(),
						info.data.cold_bytes === null ? null : fmtBytes(info.data.cold_bytes)
					)}
					{@render row(
						m.settings_about_data_logs(),
						info.data.logs_bytes === null ? null : fmtBytes(info.data.logs_bytes)
					)}
					{@render row(
						m.settings_about_data_free(),
						info.data.free_bytes === null ? null : fmtBytes(info.data.free_bytes)
					)}
				</dl>
			</details>
			<details class="border-t border-base-300">
				<summary class={FOLD}
					><h3 id="about-formats" class="inline text-body font-semibold">
						{m.settings_about_formats()}
					</h3></summary
				>
				<dl class="flex flex-col gap-1 pb-4">
					{@render row(m.settings_about_store_schema(), info.data_formats.store_schema)}
					{@render row(m.settings_about_index(), info.data_formats.index)}
					{@render row(
						m.settings_about_rebuild(),
						info.data_formats.rebuild
							? info.data_formats.rebuild.phase === 'failed'
								? m.settings_about_rebuild_failed()
								: info.data_formats.rebuild.phase === 'done'
									? m.settings_about_rebuild_idle()
									: m.settings_about_rebuild_running({
											done: formatCount(info.data_formats.rebuild.done, locale),
											total: formatCount(info.data_formats.rebuild.total, locale)
										})
							: m.settings_about_rebuild_idle()
					)}
				</dl>
			</details>
		</div>
	</section>
{/if}
