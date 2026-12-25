<script lang="ts">
	// A source's settings (SRC-15c, §18.8), a form generated from its `config_schema`. It starts from
	// the saved `config` (WEBFEAT-03), or each setting's default when nothing is saved; a save
	// replaces the settings, which the text says. The checks save a round trip; the server judges and its
	// sentence is shown. Settings the form can't draw are named, never guessed at.
	import { tick, untrack } from 'svelte';
	import { ApiError } from '$lib/api/client';
	import { m } from '$lib/paraglide/messages.js';
	import Dialog from '$lib/ui/overlays/Dialog.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import Select from '$lib/ui/fields/Select.svelte';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import {
		blankRow,
		cellKey,
		initialValues,
		isList,
		parseSchema,
		toConfig,
		validate,
		type Errors,
		type ListField,
		type Row,
		type ScalarField
	} from './config-form';
	import type { Source } from './sources';

	interface Props {
		open?: boolean;
		source: Source;
		/**
		 * Sends `PATCH /sources/{id}` with this `config`, and the admin password for an account
		 * source; resolves with its new row when the server took it.
		 */
		onsave: (config: Record<string, unknown>, password?: string) => Promise<Source>;
	}
	let { open = $bindable(false), source: s, onsave }: Props = $props();

	const fields = $derived(parseSchema(s.config_schema) ?? []);
	const drawn = $derived(fields.filter((f) => f.kind !== 'unsupported'));
	const skipped = $derived(fields.filter((f) => f.kind === 'unsupported'));
	const uid = $props.id();
	const cancelId = `${uid}-cancel`;
	const formId = `${uid}-form`;

	let scalars = $state<Record<string, string | boolean>>({});
	let lists = $state<Record<string, (string | Row)[]>>({});
	let errors = $state<Errors>({});
	let problem = $state('');
	let busy = $state(false);
	// An account source's settings are saved with the admin password. Never kept past the dialog.
	const asksPassword = $derived(s.consent === 'account');
	// Its credentials are for the address in these settings: another address removes them.
	const holdsKey = $derived(
		asksPassword && s.credential_spec.some((c) => s.credentials.includes(c.name))
	);
	let removed = $state(false);
	// Whether that turned the source off.
	let turnedOff = $state(false);
	let password = $state('');
	let passwordError = $state('');

	function reset() {
		const v = initialValues(fields, s.config);
		scalars = {};
		lists = {};
		for (const [k, x] of Object.entries(v))
			if (Array.isArray(x)) lists[k] = [...x];
			else scalars[k] = x;
		errors = {};
		problem = '';
		password = '';
		passwordError = '';
		removed = false;
	}
	$effect(() => {
		if (open) untrack(reset);
	});
	$effect(() => {
		if (!open) untrack(() => (password = ''));
	});

	async function submit(e: Event) {
		e.preventDefault();
		if (busy) return;
		const values = { ...scalars, ...lists } as Parameters<typeof validate>[1];
		errors = validate(fields, values);
		if (Object.keys(errors).length > 0) {
			problem = m.sources_cfg_fix();
			return;
		}
		passwordError = '';
		if (asksPassword && password === '') {
			passwordError = m.sources_cx_password_needed();
			return;
		}
		problem = '';
		busy = true;
		const wasOn = s.enabled;
		try {
			const now = await onsave(
				toConfig(fields, values, s.config),
				asksPassword ? password : undefined
			);
			password = '';
			if (now.credentials_removed.length === 0) open = false;
			else {
				turnedOff = wasOn && !now.enabled;
				removed = true;
				await tick();
				document.getElementById(cancelId)?.focus();
			}
		} catch (err) {
			if (!(err instanceof ApiError) || err.status === 0) problem = m.sources_error_network();
			else if (err.code === 'bad_password' || err.code === 'confirm_required') {
				problem =
					err.code === 'bad_password'
						? m.sources_cx_wrong_password()
						: m.sources_cx_password_needed();
				password = '';
			} else
				problem = err.message
					? m.sources_cx_gate({ reason: err.message })
					: m.sources_error_code({ code: err.code });
		} finally {
			busy = false;
		}
	}
</script>

{#snippet control(f: ScalarField, o: Record<string, string | boolean>, err: string, row: number)}
	{#if f.kind === 'boolean'}
		<Checkbox
			label={row ? m.sources_cfg_item({ label: f.label, n: row }) : f.label}
			checked={o[f.name] === true}
			onchange={(e) => (o[f.name] = e.currentTarget.checked)}
		/>
	{:else}
		<Field
			label={row ? m.sources_cfg_item({ label: f.label, n: row }) : f.label}
			help={f.help}
			error={err}
			required={f.required}
		>
			{#snippet children(c)}
				{#if f.kind === 'enum'}
					<Select
						{...c}
						options={f.options.map((v) => ({ value: v, label: v }))}
						placeholder={f.required ? undefined : m.sources_cfg_not_set()}
						bind:value={o[f.name] as string}
					/>
				{:else}
					<Input
						{...c}
						bind:value={o[f.name] as string}
						type="text"
						inputmode={f.kind === 'integer'
							? 'numeric'
							: f.kind === 'number'
								? 'decimal'
								: undefined}
					/>
				{/if}
			{/snippet}
		</Field>
	{/if}
{/snippet}

{#snippet list(f: ListField)}
	{@const rows = lists[f.name] ?? []}
	<fieldset class="flex flex-col gap-2" data-testid="cfg-{f.name}">
		<legend class="text-small font-medium">{f.label}</legend>
		{#if f.help}<p class="text-small text-muted-text">{f.help}</p>{/if}
		{#each rows as row, i (i)}
			<div class="flex flex-wrap items-start gap-2" data-testid="cfg-{f.name}-row">
				<div class="flex min-w-0 flex-1 flex-col gap-2">
					{#if typeof row === 'string'}
						<Field error={errors[cellKey(f.name, i)]}>
							{#snippet children(c)}
								<Input
									{...c}
									bind:value={rows[i] as string}
									aria-label={m.sources_cfg_item({ label: f.label, n: i + 1 })}
								/>
							{/snippet}
						</Field>
					{:else}
						{#each f.item as sub (sub.name)}
							{@render control(sub, row, errors[cellKey(f.name, i, sub.name)] ?? '', i + 1)}
						{/each}
						{#if errors[cellKey(f.name, i)]}<p class="text-small text-error">
								{errors[cellKey(f.name, i)]}
							</p>{/if}
					{/if}
				</div>
				<Button dense onclick={() => (lists[f.name] = rows.filter((_, k) => k !== i))}>
					{m.sources_cfg_remove()}<span class="sr-only"> {f.label} {i + 1}</span>
				</Button>
			</div>
		{/each}
		{#if errors[f.name]}<p class="text-small text-error" role="alert">{errors[f.name]}</p>{/if}
		<div>
			<Button
				dense
				onclick={() => (lists[f.name] = [...rows, f.kind === 'strings' ? '' : blankRow(f)])}
				disabled={f.maxItems !== undefined && rows.length >= f.maxItems}
				data-testid="cfg-{f.name}-add"
			>
				{m.sources_cfg_add()}<span class="sr-only"> {f.label}</span>
			</Button>
		</div>
	</fieldset>
{/snippet}

<Dialog
	bind:open
	title={m.sources_cfg_title({ name: s.name })}
	closeLabel={m.sources_cx_close()}
	initialFocus={() => document.getElementById(cancelId)}
>
	{#if removed}
		<div role="status" data-testid="cfg-removed">
			<Banner kind="info">
				{turnedOff ? m.sources_cfg_key_removed_off() : m.sources_cfg_key_removed()}
			</Banner>
		</div>
	{/if}
	<form
		id={formId}
		hidden={removed}
		class="flex flex-col gap-4"
		onsubmit={submit}
		autocomplete="off"
		novalidate
	>
		<p data-testid="cfg-intro">
			{s.config ? m.sources_cfg_intro_saved() : m.sources_cfg_intro()}
		</p>
		{#if holdsKey}
			<p data-testid="cfg-key-note">
				{s.enabled ? m.sources_cfg_key_note_on() : m.sources_cfg_key_note()}
			</p>
		{/if}
		{#each drawn as f (f.name)}
			{#if isList(f)}
				{@render list(f)}
			{:else}
				{@render control(f, scalars, errors[f.name] ?? '', 0)}
			{/if}
		{/each}
		{#each skipped as f (f.name)}
			<p class="text-small text-muted-text" data-testid="cfg-unsupported">
				{m.sources_cfg_unsupported({ label: f.label })}
			</p>
		{/each}
		{#if skipped.length > 0}
			<p class="text-small" id="{uid}-save-off" data-testid="cfg-save-off">
				{m.sources_cfg_save_off()}
			</p>
		{/if}
		{#if fields.length === 0}
			<p class="text-muted-text" data-testid="cfg-unsupported">{m.sources_cfg_none()}</p>
		{/if}
		{#if asksPassword && drawn.length > 0 && skipped.length === 0}
			<Field
				label={m.sources_cx_password()}
				help={m.sources_cx_password_help()}
				error={passwordError}
				required
			>
				{#snippet children(c)}
					<Input
						{...c}
						type="password"
						bind:value={password}
						autocomplete="current-password"
						data-testid="cfg-password"
					/>
				{/snippet}
			</Field>
		{/if}
		{#if problem}<div data-testid="cfg-problem"><Banner kind="error">{problem}</Banner></div>{/if}
	</form>
	{#snippet footer()}
		<Button id={cancelId} onclick={() => (open = false)} data-testid="cfg-cancel">
			{removed ? m.sources_cx_close() : m.sources_cx_cancel()}
		</Button>
		{#if !removed}<Button
				variant="primary"
				type="submit"
				form={formId}
				loading={busy}
				disabled={drawn.length === 0 || skipped.length > 0}
				aria-describedby={skipped.length > 0 ? `${uid}-save-off` : undefined}
				data-testid="cfg-save"
			>
				{m.sources_cfg_save()}
			</Button>{/if}
	{/snippet}
</Dialog>
