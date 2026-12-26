<script lang="ts">
	// Add a worker (§19.7, WK-14's join flow; §10.14): a name and the admin password make one join
	// token, shown once with the way to use it for each kind of install, until the worker joins or
	// the token expires.
	//
	// The token is a secret that lets a computer into the cluster, so: it's held only in this
	// component's state, never logged, put in a URL or in storage; it's dropped when the dialog
	// closes, when it expires and when the worker joins (it's spent); and it's never shown again once
	// the dialog is closed (reopening starts at the first step). The password is dropped from state
	// as the request goes out. The commands carry the token too, so they're dropped with it.
	import { onDestroy, tick } from 'svelte';
	import { ApiError } from '$lib/api/client';
	import { m } from '$lib/paraglide/messages.js';
	import Dialog from '$lib/ui/overlays/Dialog.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import SegmentedControl from '$lib/ui/controls/SegmentedControl.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import Textarea from '$lib/ui/fields/Textarea.svelte';
	import { copyText } from '$lib/util/clipboard';
	import {
		countdown,
		JOIN_KINDS,
		NAME,
		secondsLeft,
		type JoinKind,
		type TokenCreated
	} from './logic';
	import type { WorkersStore } from './store.svelte';
	import { failureWords, passwordWords } from './words';

	interface Props {
		open?: boolean;
		store: WorkersStore;
		/** Clock for the countdown, for tests. */
		now?: () => number;
	}
	let { open = $bindable(false), store, now = Date.now }: Props = $props();

	const uid = $props.id();
	const formId = `${uid}-form`;
	const closeId = `${uid}-close`;
	let destroyed = false;
	/** Counts closes, so a request from before one is told apart from a request after it. */
	let opening = 0;
	/** The token step ended (spent or expired): focus moves to the button that closes. */
	function ended() {
		drop();
		void tick().then(() => document.getElementById(closeId)?.focus());
	}
	let step2: HTMLElement | undefined = $state();

	// Step 1.
	let name = $state('');
	let password = $state('');
	let nameError = $state('');
	let passwordError = $state('');
	let problem = $state('');
	let busy = $state(false);

	// Step 2: the one response. Null before it, and again once it's spent, expired or closed.
	let created = $state.raw<TokenCreated | null>(null);
	/** The name it was made for; kept after the token is dropped, for the "joined"/"expired" line. */
	let forName = $state('');
	let expired = $state(false);
	let joined = $state(false);
	let kind = $state<JoinKind>('cli_read');
	let left = $state(0);
	let ticker: ReturnType<typeof setInterval> | undefined;

	function drop() {
		created = null;
		clearInterval(ticker);
		ticker = undefined;
	}
	function tickClock() {
		if (!created) return;
		left = secondsLeft(created.expires_at, now());
		if (left === 0) {
			expired = true;
			ended();
		}
	}

	async function submit(e: Event) {
		e.preventDefault();
		if (busy) return;
		const wanted = name.trim();
		nameError = NAME.test(wanted) ? '' : m.workers_add_name_invalid();
		passwordError = password === '' ? m.workers_password_needed() : '';
		if (nameError || passwordError) return;
		problem = '';
		busy = true;
		const typed = password;
		password = '';
		const mine = opening;
		try {
			const r = await store.createToken(wanted, typed);
			// Closed (or closed and opened again) while waiting: this token is never shown.
			if (!open || destroyed || mine !== opening) return;
			created = r;
			forName = r.name;
			expired = false;
			joined = false;
			kind = 'cli_read';
			tickClock();
			ticker = setInterval(tickClock, 1000);
			await tick();
			step2?.querySelector<HTMLElement>('[data-copy="command"]')?.focus();
		} catch (err) {
			const words = passwordWords(err);
			if (words) passwordError = words;
			else if (err instanceof ApiError && err.code === 'bad_name')
				nameError = m.workers_add_name_invalid();
			else if (err instanceof ApiError && err.code === 'name_in_use')
				nameError = m.workers_add_name_taken();
			else if (err instanceof ApiError && err.code === 'too_many_tokens')
				problem = m.workers_add_too_many_tokens();
			else problem = failureWords(err, wanted);
		} finally {
			busy = false;
		}
	}

	// The worker shows up in the list once it has joined: the token is spent, so it goes.
	$effect(() => {
		const list = store.list;
		if (!created || !list) return;
		const n = created.name;
		if (list.workers.some((w) => w.name === n)) {
			joined = true;
			ended();
		}
	});

	// Closing drops everything; reopening starts at the first step.
	$effect(() => {
		if (!open) {
			opening++;
			drop();
			password = '';
			name = '';
			nameError = '';
			passwordError = '';
			problem = '';
			forName = '';
			expired = false;
			joined = false;
			copied = '';
		}
	});
	onDestroy(() => {
		destroyed = true;
		drop();
		password = '';
	});

	const kinds = $derived(
		JOIN_KINDS.map((k) => ({
			value: k,
			label: {
				cli_read: m.workers_add_kind_cli_read,
				docker_run: m.workers_add_kind_docker_run,
				compose: m.workers_add_kind_compose,
				unraid: m.workers_add_kind_unraid,
				windows: m.workers_add_kind_windows
			}[k]()
		}))
	);
	const kindHelp = $derived(
		{
			cli_read: m.workers_add_help_cli_read,
			docker_run: m.workers_add_help_docker_run,
			compose: m.workers_add_help_compose,
			unraid: m.workers_add_help_unraid,
			windows: m.workers_add_help_windows
		}[kind]()
	);

	// Which copy button last worked, or `manual:<field>` when the browser wouldn't copy.
	let copied = $state('');
	$effect(() => {
		void kind;
		copied = '';
	});
	async function copy(field: 'command' | 'token' | 'address', text: string) {
		const r = await copyText(text);
		copied = r === 'copied' ? field : `manual:${field}`;
		if (r === 'manual') {
			const el = step2?.querySelector(`[data-copy="${field}"]`);
			if (el instanceof HTMLTextAreaElement || el instanceof HTMLInputElement) {
				el.focus();
				el.select();
			}
		}
	}
	const copyLabel = (field: string) => (copied === field ? m.workers_copied() : m.workers_copy());
</script>

<Dialog
	bind:open
	title={m.workers_add_title()}
	closeLabel={m.workers_close()}
	initialFocus={() => document.getElementById(formId)?.querySelector('input')}
>
	{#if created}
		<div class="flex flex-col gap-4" data-testid="add-token-step" bind:this={step2}>
			<Banner kind="warning">{m.workers_add_once({ name: created.name })}</Banner>
			<div class="flex flex-col gap-2">
				<span class="text-small font-medium">{m.workers_add_how()}</span>
				<SegmentedControl
					class="flex-wrap"
					options={kinds}
					bind:value={kind}
					label={m.workers_add_how()}
					dense
				/>
				<p class="text-small text-muted-text" data-testid="add-kind-help">{kindHelp}</p>
				<!-- As tall as the whole command, up to half the window; then it scrolls. A browser without
				     `field-sizing` keeps the field's own four lines. A style, not a utility class: those
				     load with the first page. -->
				<Textarea
					readonly
					mono
					spellcheck="false"
					class="max-h-(--notice-max-height) text-caption"
					style="field-sizing:content"
					aria-label={kinds.find((k) => k.value === kind)?.label}
					value={created.commands[kind]}
					data-copy="command"
					data-testid="add-command"
				/>
				<div>
					<Button dense onclick={() => created && copy('command', created.commands[kind])}
						>{copyLabel('command')}</Button
					>
				</div>
			</div>
			<Field label={m.workers_add_token()}>
				{#snippet children(c)}
					<div class="flex gap-2">
						<Input
							{...c}
							data-copy="token"
							readonly
							mono
							value={created?.token ?? ''}
							spellcheck="false"
							autocomplete="off"
							data-testid="add-token"
						/>
						<Button onclick={() => created && copy('token', created.token)}
							>{copyLabel('token')}</Button
						>
					</div>
				{/snippet}
			</Field>
			<Field label={m.workers_add_address()}>
				{#snippet children(c)}
					<div class="flex gap-2">
						<Input
							{...c}
							data-copy="address"
							readonly
							mono
							value={created?.address ?? ''}
							spellcheck="false"
							data-testid="add-address"
						/>
						<Button onclick={() => created && copy('address', created.address)}
							>{copyLabel('address')}</Button
						>
					</div>
				{/snippet}
			</Field>
			<p class="text-small text-muted-text tabular-nums" data-testid="add-expires">
				{m.workers_add_expires({ time: countdown(left) })}
			</p>
			<div role="status" class="text-small">
				{#if copied.startsWith('manual:')}{m.workers_copy_manual()}{/if}
			</div>
			<p role="status" class="text-small" data-testid="add-waiting">
				{m.workers_add_waiting({ name: created.name })}
			</p>
		</div>
	{:else if joined || expired}
		<div role="status" data-testid="add-ended">
			{#if joined}
				<Banner kind="success" live={false}>{m.workers_add_joined({ name: forName })}</Banner>
			{:else}
				<Banner kind="warning" live={false}>{m.workers_add_expired()}</Banner>
			{/if}
		</div>
	{:else}
		<form id={formId} class="flex flex-col gap-4" onsubmit={submit} autocomplete="off" novalidate>
			<p>{m.workers_add_intro()}</p>
			<Field
				label={m.workers_add_name()}
				help={m.workers_add_name_help()}
				error={nameError}
				required
			>
				{#snippet children(c)}
					<Input
						{...c}
						bind:value={name}
						mono
						maxlength={63}
						autocapitalize="none"
						spellcheck="false"
						data-testid="add-name"
					/>
				{/snippet}
			</Field>
			<Field
				label={m.workers_password()}
				help={m.workers_add_password_help()}
				error={passwordError}
				required
			>
				{#snippet children(c)}
					<Input
						{...c}
						type="password"
						bind:value={password}
						autocomplete="current-password"
						data-testid="add-password"
					/>
				{/snippet}
			</Field>
			{#if problem}<Banner kind="error">{problem}</Banner>{/if}
		</form>
	{/if}
	{#snippet footer()}
		{#if created || joined || expired}
			<Button id={closeId} variant={joined ? 'primary' : 'secondary'} onclick={() => (open = false)}
				>{joined ? m.workers_done() : m.workers_close()}</Button
			>
		{:else}
			<Button onclick={() => (open = false)}>{m.workers_cancel()}</Button>
			<Button variant="primary" type="submit" form={formId} loading={busy} data-testid="add-create"
				>{m.workers_add_create()}</Button
			>
		{/if}
	{/snippet}
</Dialog>
