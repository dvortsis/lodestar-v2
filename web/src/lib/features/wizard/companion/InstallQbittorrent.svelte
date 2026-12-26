<script lang="ts">
	// "Install qBittorrent for me" on the download-client step (§10.10.10, §18.10). Offered only
	// when the server says this build can install it; the confirmation shows the server's own
	// offer, and nothing is fetched until the user confirms it.
	import { onDestroy, onMount, tick } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { formatBytes } from '$lib/format';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import { missing } from '$lib/ui/part/part';
	import { createInstall, type DownloadsCode, type Failure } from './install.svelte';

	interface Props {
		/** The client was installed and added to Integrations: reload the step's field. */
		oninstalled: () => void;
	}
	let { oninstalled }: Props = $props();

	const install = createInstall(() => oninstalled());
	/** True while the install runs: the step must not move on and lose its result. */
	export const busy = () => install.phase === 'installing';
	let root = $state<HTMLElement>();
	let last = install.phase;
	// Each click replaces the button that had focus: move focus to what replaced it (never on load).
	$effect(() => {
		const now = install.phase;
		if (now === last) return;
		const was = last;
		last = now;
		if (was === 'checking') return;
		void tick().then(() => {
			// A button that stays (loading) keeps focus; only a lost focus is moved.
			const at = document.activeElement;
			if (at && at !== document.body && root?.contains(at)) return;
			root?.querySelector<HTMLElement>('[data-cmp-focus]')?.focus();
		});
	});
	onMount(() => void install.check());
	onDestroy(() => install.destroy());

	const reasons: Record<Failure, () => string> = {
		native_in_container: () => m.wizard_cmp_err_container(),
		unsupported_platform: () => m.wizard_cmp_err_platform(),
		awaiting_pin: () => m.wizard_cmp_err_pin(),
		no_build: () => m.wizard_cmp_err_build(),
		guided_only: () => m.wizard_cmp_err_guided(),
		already_current: () => m.wizard_cmp_err_current(),
		confirmation_mismatch: () => m.wizard_cmp_err_mismatch(),
		unsandboxed_unconfirmed: () => m.wizard_cmp_err_unsandboxed(),
		not_wired: () => m.wizard_cmp_err_not_wired(),
		busy: () => m.wizard_cmp_err_busy(),
		companions_unavailable: () => m.wizard_cmp_err_off(),
		no_launch_profile: () => m.wizard_cmp_err_profile(),
		// Worded by `start.ts`, which loads once one of these comes; this if it can't.
		start_no_answer: () => m.wizard_cmp_err_other(),
		start_ended: () => m.wizard_cmp_err_other(),
		start_not_made: () => m.wizard_cmp_err_other(),
		start_port_taken: () => m.wizard_cmp_err_other(),
		start_noexec: () => m.wizard_cmp_err_other(),
		start_noexec_unknown: () => m.wizard_cmp_err_other(),
		other: () => m.wizard_cmp_err_other()
	};
	// Only a refusal that a fresh offer could change is worth retrying.
	const retryable = $derived(
		install.failure === 'busy' ||
			install.failure === 'confirmation_mismatch' ||
			install.failure === 'unsandboxed_unconfirmed' ||
			install.failure === 'other' ||
			install.failure?.startsWith('start_')
	);
	const offer = $derived(install.offer);
	// The sandbox it would run in here (owner cq3): anything but full warns; none needs the
	// acknowledgement for the install button to be enabled.
	const sandboxLevel = $derived(offer?.sandbox.level ?? 'full');
	const sandboxWords = $derived(
		sandboxLevel === 'none'
			? m.wizard_cmp_sandbox_none()
			: sandboxLevel === 'partial'
				? m.wizard_cmp_sandbox_partial()
				: m.wizard_cmp_sandbox_full()
	);
	let accepted = $state(false);
	const needsAccept = $derived(sandboxLevel === 'none');
	// Each offer is acknowledged on its own: a fresh one starts unticked.
	$effect.pre(() => {
		void offer;
		accepted = false;
	});
	let downloads = $state('');
	const downloadsWords: Record<DownloadsCode, () => string> = {
		downloads_required: () => m.settings_companions_downloads_required(),
		bad_downloads: () => m.settings_companions_downloads_bad(),
		downloads_not_found: () => m.settings_companions_downloads_not_found(),
		downloads_overlap_data: () => m.settings_companions_downloads_overlap_data(),
		downloads_inside_companion: () => m.settings_companions_downloads_inside_companion(),
		takes_no_downloads: () => m.settings_companions_downloads_takes_none(),
		downloads_not_writable: () => m.settings_companions_downloads_not_writable()
	};
	const downloadsError = $derived(
		install.downloadsRefusal ? downloadsWords[install.downloadsRefusal]() : ''
	);
</script>

{#if install.phase !== 'hidden' && install.phase !== 'checking'}
	<section
		class="flex flex-col gap-3 rounded-lg border border-field-border p-4"
		data-testid="wizard-cmp"
		aria-labelledby="wizard-cmp-title"
		bind:this={root}
	>
		<h3 id="wizard-cmp-title" class="text-body-lg font-semibold">{m.wizard_cmp_title()}</h3>

		{#if install.phase === 'ready' || install.phase === 'asking'}
			<p class="text-body" tabindex="-1" data-cmp-focus>{m.wizard_cmp_lead()}</p>
			<div>
				<Button onclick={() => void install.ask()} loading={install.phase === 'asking'}
					>{m.wizard_cmp_install()}</Button
				>
			</div>
		{:else if install.phase === 'confirm' && offer}
			<p class="text-body" tabindex="-1" data-cmp-focus>{m.wizard_cmp_confirm_lead()}</p>
			<dl class="flex flex-col gap-2 text-body" data-testid="wizard-cmp-offer">
				<div class="flex flex-col">
					<dt class="text-muted-text">{m.wizard_cmp_program()}</dt>
					<dd>{offer.name}</dd>
				</div>
				<div class="flex flex-col">
					<dt class="text-muted-text">{m.wizard_cmp_version()}</dt>
					<dd>
						{offer.version}{#if offer.replaces}{` (${m.wizard_cmp_replaces({ version: offer.replaces })})`}{/if}
					</dd>
				</div>
				<div class="flex flex-col">
					<dt class="text-muted-text">{m.wizard_cmp_licence()}</dt>
					<dd>{offer.licence}</dd>
				</div>
				<div class="flex flex-col">
					<dt class="text-muted-text">{m.wizard_cmp_size()}</dt>
					<dd>{formatBytes(offer.size_bytes)}</dd>
				</div>
				<div class="flex flex-col">
					<dt class="text-muted-text">{m.wizard_cmp_sha()}</dt>
					<dd class="break-all font-mono">{offer.sha256}</dd>
				</div>
				<div class="flex flex-col">
					<dt class="text-muted-text">{m.wizard_cmp_where()}</dt>
					<dd>{m.wizard_cmp_where_value()}</dd>
				</div>
				<div class="flex flex-col">
					<dt class="text-muted-text">{m.wizard_cmp_sandbox()}</dt>
					<dd data-testid="wizard-cmp-sandbox">{sandboxWords}</dd>
				</div>
			</dl>
			{#if sandboxLevel !== 'full'}
				<Banner kind="warning">
					<span data-testid="wizard-cmp-sandbox-warning" data-sandbox-level={sandboxLevel}
						>{sandboxLevel === 'none'
							? m.wizard_cmp_sandbox_warning_none()
							: m.wizard_cmp_sandbox_warning_partial()}</span
					>
				</Banner>
			{/if}
			{#if needsAccept}
				<Checkbox
					label={m.wizard_cmp_sandbox_accept()}
					bind:checked={accepted}
					data-testid="wizard-cmp-sandbox-accept"
				/>
			{/if}
			{#if offer.disk_read_only && !offer.replaces}
				{#await import('../../settings/companions/service') then { serviceWords }}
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
			<div class="flex flex-wrap gap-2">
				<Button
					variant="primary"
					disabled={needsAccept && !accepted}
					onclick={() => {
						if (needsAccept && !accepted) return;
						void install.confirm(downloads.trim() || undefined, needsAccept && accepted);
					}}>{m.wizard_cmp_confirm()}</Button
				>
				<Button variant="quiet" onclick={() => install.decline()}>{m.wizard_cmp_decline()}</Button>
			</div>
		{:else if install.phase === 'installing'}
			<div tabindex="-1" data-cmp-focus>
				<Banner kind="info" title={m.wizard_cmp_installing()}
					>{m.wizard_cmp_installing_note()}</Banner
				>
			</div>
			<div>
				<Button loading>{m.wizard_cmp_installing()}</Button>
			</div>
		{:else if install.phase === 'done'}
			<div tabindex="-1" data-cmp-focus>
				<Banner kind="success" title={m.wizard_cmp_done()}>{m.wizard_cmp_done_note()}</Banner>
			</div>
		{:else if install.phase === 'failed' && install.failure}
			<div tabindex="-1" data-cmp-focus>
				<Banner kind="error" title={m.wizard_cmp_failed()}>
					{#if install.failure.startsWith('start_')}
						{@const code = install.failure}
						{#await import('../../settings/companions/start') then { startWords }}
							{startWords(code)}
						{:catch}
							{reasons[code]()}
						{/await}
					{:else}
						{reasons[install.failure]()}
					{/if}
				</Banner>
			</div>
			{#if retryable}
				<div>
					<Button onclick={() => void install.ask()}>{m.wizard_cmp_retry()}</Button>
				</div>
			{/if}
		{/if}
	</section>
{/if}
