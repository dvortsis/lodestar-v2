<script lang="ts">
	// The install confirmation: everything the server's offer says, then Install. Nothing is fetched
	// until the button is pressed, and the request carries only the offer's version and SHA-256.
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import Dialog from '$lib/ui/overlays/Dialog.svelte';
	import { missing } from '$lib/ui/part/part';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { ApiError } from '$lib/api/client';
	import {
		bytesText,
		failureWords,
		isStart,
		wordsFor,
		type Companion,
		type InstallOffer
	} from './logic';

	interface Props {
		offer: InstallOffer;
		/**
		 * Where it runs, as the companion's row says (`runs`, X-cmp-egress-api). Left out (the
		 * setup flow), it's what an install here does: Lodestar runs it.
		 */
		runs?: Companion['runs'];
		/** Why it can't run here, for `not_here`. */
		refusal?: string | null;
		busy: boolean;
		/**
		 * The install's failure, if any (falsy for none). Worded here, in the lazily loaded dialog, so
		 * a downloads refusal shows on its field and the first view carries none of its sentences.
		 */
		error: unknown;
		/**
		 * `downloads` is what was typed (trimmed), or undefined when the field is empty.
		 * `acceptUnsandboxed` is the acknowledgement a sandbox level of `none` needs.
		 */
		onconfirm: (downloads?: string, acceptUnsandboxed?: boolean) => void;
		onclose: () => void;
	}
	let {
		offer,
		runs = 'lodestar',
		refusal = null,
		busy,
		error,
		onconfirm,
		onclose
	}: Props = $props();
	let open = $state(true);
	/**
	 * "Where it runs" from `runs`, not a fixed sentence; `not_here` adds why. An install puts even
	 * a companion you ran yourself (`yours`) under Lodestar, so that one reads as `lodestar`.
	 */
	const where = $derived(
		runs === 'own_container'
			? m.settings_companions_runs_own_container()
			: runs === 'not_here'
				? `${m.settings_companions_runs_not_here()} ${wordsFor(refusal)}`
				: m.settings_companions_runs_lodestar()
	);
	// qBittorrent's downloads folder: asked for when Lodestar will run it (an install puts a `yours`
	// one under Lodestar too). Every other companion refuses one, so it gets no field.
	const askDownloads = $derived(
		offer.id === 'qbittorrent' && runs !== 'own_container' && runs !== 'not_here'
	);
	let downloads = $state('');
	const DOWNLOADS: Record<string, () => string> = {
		downloads_required: m.settings_companions_downloads_required,
		bad_downloads: m.settings_companions_downloads_bad,
		downloads_not_found: m.settings_companions_downloads_not_found,
		downloads_overlap_data: m.settings_companions_downloads_overlap_data,
		downloads_inside_companion: m.settings_companions_downloads_inside_companion,
		takes_no_downloads: m.settings_companions_downloads_takes_none,
		downloads_not_writable: m.settings_companions_downloads_not_writable
	};
	const errorCode = $derived(error instanceof ApiError ? error.code : '');
	const errorWords = $derived(error ? failureWords(error) : '');
	const downloadsError = $derived(
		askDownloads && Object.hasOwn(DOWNLOADS, errorCode) ? DOWNLOADS[errorCode]!() : ''
	);
	// The sandbox it runs in here (owner cq3), as the offer says. Anything but full warns; none needs
	// the acknowledgement for Install to be enabled.
	const sandboxLevel = $derived(offer.sandbox.level);
	const SANDBOX_WORDS: Record<InstallOffer['sandbox']['level'], () => string> = {
		full: m.settings_companions_sandbox_full,
		partial: m.settings_companions_sandbox_partial,
		none: m.settings_companions_sandbox_none
	};
	let accepted = $state(false);
	const needsAccept = $derived(sandboxLevel === 'none');
	const size = $derived(bytesText(offer.size_bytes, currentLocale()));
	// The checksum's halves: the one break opportunity is between them, so it wraps 32+32.
	const shaHead = $derived((offer.sha256 ?? '').slice(0, 32));
	const shaTail = $derived((offer.sha256 ?? '').slice(32));
	const rows = $derived([
		[m.settings_companions_offer_program(), offer.name],
		[
			m.settings_companions_offer_version(),
			offer.replaces
				? m.settings_companions_offer_update({ from: offer.replaces, to: offer.version })
				: offer.version
		],
		[m.settings_companions_offer_licence(), offer.licence],
		[m.settings_companions_offer_size(), size],
		[m.settings_companions_offer_runs(), where],
		[m.settings_companions_offer_sandbox(), SANDBOX_WORDS[sandboxLevel]()]
	]);
</script>

<Dialog
	bind:open
	title={offer.replaces
		? m.settings_companions_update_title({ name: offer.name })
		: m.settings_companions_install_title({ name: offer.name })}
	closeLabel={m.settings_companions_close()}
	onOpenChange={(o) => {
		if (!o) onclose();
	}}
	initialFocus={() => document.querySelector<HTMLElement>('[data-install-cancel]')}
>
	<div class="flex flex-col gap-4">
		<p class="text-small">{m.settings_companions_offer_intro()}</p>
		<dl class="grid grid-cols-1 gap-2 text-small large:grid-cols-2 large:gap-x-4">
			{#each rows as [k, v], i (k)}
				<dt class="text-muted-text">{k}</dt>
				<dd class="break-words" data-offer-field={i} data-testid={`offer-field-${i}`}>{v}</dd>
			{/each}
			<!-- The checksum is 64 characters: it takes the dialog's whole width, under its label. Hex has
			     no break opportunity, so it wraps only at the <wbr> (32+32) when 64 don't fit; a half that
			     can't fit breaks anywhere rather than overflow. <wbr> adds no character to a copy. -->
			<dt class="text-muted-text large:col-span-2">{m.settings_companions_offer_sha()}</dt>
			<dd class="font-mono text-caption wrap-anywhere large:col-span-2" data-offer-sha>
				{shaHead}<wbr />{shaTail}
			</dd>
		</dl>
		{#if sandboxLevel !== 'full'}
			<Banner kind="warning">
				<span data-testid="offer-sandbox-warning" data-sandbox-level={sandboxLevel}
					>{sandboxLevel === 'none'
						? m.settings_companions_sandbox_warning_none()
						: m.settings_companions_sandbox_warning_partial()}</span
				>
			</Banner>
		{/if}
		{#if needsAccept}
			<Checkbox
				label={m.settings_companions_sandbox_acknowledge()}
				bind:checked={accepted}
				data-testid="offer-sandbox-accept"
			/>
		{/if}
		{#if askDownloads}
			{#if offer.disk_read_only && !offer.replaces}
				<!-- It informs and locks nothing: a folder the system opened to Lodestar is still taken. -->
				{#await import('./service') then { serviceWords }}
					<Banner kind="info">{serviceWords()}</Banner>
				{:catch}
					{#await missing() then Line}<Line />{/await}
				{/await}
			{/if}
			<Field
				label={m.settings_companions_downloads_label()}
				help={offer.replaces
					? m.settings_companions_downloads_help_update()
					: m.settings_companions_downloads_help()}
				error={downloadsError}
			>
				{#snippet children(props)}
					<Input
						{...props}
						bind:value={downloads}
						autocomplete="off"
						spellcheck="false"
						placeholder="/srv/downloads"
					/>
				{/snippet}
			</Field>
		{/if}
		{#if isStart(errorCode)}
			{#await import('./start') then { startWords }}
				<Banner kind="error">{startWords(errorCode)}</Banner>
			{:catch}
				<Banner kind="error">{errorWords}</Banner>
			{/await}
		{:else if errorWords && !downloadsError}<Banner kind="error">{errorWords}</Banner>{/if}
	</div>
	{#snippet footer()}
		<Button data-install-cancel onclick={() => (open = false)}
			>{m.settings_companions_cancel()}</Button
		>
		<Button
			variant="primary"
			loading={busy}
			disabled={needsAccept && !accepted}
			onclick={() => {
				if (needsAccept && !accepted) return;
				onconfirm(
					askDownloads ? downloads.trim() || undefined : undefined,
					needsAccept && accepted
				);
			}}
		>
			{offer.replaces ? m.settings_companions_update() : m.settings_companions_install()}
		</Button>
	{/snippet}
</Dialog>
