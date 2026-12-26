<script lang="ts">
	// One output's own adult setting (`content.export_adult`, `content.torznab_adult`, §20.9): off by
	// default, and the 18+ question before it's turned on. Nothing to turn it off.
	import { onDestroy, onMount, type Component, type ComponentProps } from 'svelte';
	import { ApiError, api } from '$lib/api/client';
	import type { components } from '$lib/api/schema';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Toggle from '$lib/ui/fields/Toggle.svelte';

	interface Props {
		field: 'export_adult' | 'torznab_adult';
		testid: string;
		heading: string;
		help: string;
		/** The question's title, and what turning it on does. */
		title: string;
		body: string;
	}
	let { field, testid, heading, help, title, body }: Props = $props();

	const CONTENT = { path: { section: 'content' } } as const;

	// Unknown until read; a lock names what sets it.
	let adult = $state(false);
	// `unreadable`: the value couldn't be read, so no switch is shown (it would claim a value).
	let adultState = $state<'unknown' | 'ready' | 'failed' | 'unreadable'>('unknown');
	let adultLock = $state<string | null>(null);
	let adultKey = $state(0);
	/** A change is being saved: the switch waits for it. */
	let saving = $state(false);
	let Dialog = $state<Component<ComponentProps<typeof import('./AdultDialog.svelte').default>>>();
	let asking = $state(false);
	let answer: ((ok: boolean) => void) | null = null;

	async function loadAdult() {
		try {
			const res = (await api.get('/settings/{section}', CONTENT)) as unknown as {
				fields: Partial<
					Record<string, { value?: unknown; env?: string | null; read_only?: boolean }>
				>;
			};
			const f = res.fields[field];
			adult = f?.value === true;
			adultLock = f?.env ? f.env : f?.read_only ? '' : null;
			adultState = 'ready';
		} catch {
			adultState = 'unreadable';
		}
	}

	function ask(): Promise<boolean> {
		answer?.(false);
		asking = true;
		return new Promise<boolean>((done) => {
			answer = (ok) => {
				answer = null;
				asking = false;
				done(ok);
			};
		});
	}

	async function toggleAdult(on: boolean) {
		adultState = 'ready';
		try {
			if (on) {
				// The dialog (Bits UI's overlay) loads with the first turn-on, not with the screen.
				Dialog ??= (await import('./AdultDialog.svelte')).default;
				if (!(await ask())) {
					adultKey++;
					return;
				}
			}
			// `SettingsPatch` doesn't describe its fields in schema.d.ts (see flows/adult.svelte.ts).
			const body = (on
				? { [field]: true, confirm_adult: true }
				: { [field]: false }) as unknown as components['schemas']['SettingsPatch'];
			saving = true;
			await api.patch('/settings/{section}', { ...CONTENT, body });
			adult = on;
		} catch (e) {
			// The change may have been saved and only its answer lost, so the switch shows what the server
			// has now, or isn't shown when that can't be read.
			await loadAdult();
			if (adultState === 'ready' && !(e instanceof ApiError && e.code === 'login_required'))
				adultState = 'failed';
			adultKey++;
		} finally {
			saving = false;
		}
	}

	onMount(() => void loadAdult());
	// Leaving the screen answers no.
	onDestroy(() => answer?.(false));
</script>

<!-- The id is where the Overview's row leads (`shell/find.ts`). -->
<div id="content.{field}" class="flex flex-col gap-2" role="group" aria-labelledby="{testid}-h">
	<h3 id="{testid}-h" class="text-body font-semibold">{heading}</h3>
	<p class="text-small text-muted-text">{help}</p>
	{#if adultState === 'failed'}<Banner kind="error">{m.settings_outputs_adult_failed()}</Banner
		>{/if}
	{#if adultState === 'unreadable'}
		<p class="flex flex-wrap items-center gap-3">
			{m.settings_outputs_adult_load_failed()}
			<Button onclick={() => void loadAdult()}>{m.settings_outputs_retry()}</Button>
		</p>
	{/if}
	{#if adultLock !== null}<p class="text-small">
			{adultLock
				? m.settings_outputs_adult_locked({ variable: adultLock })
				: m.settings_outputs_adult_read_only()}
		</p>{/if}
	{#if adultState === 'ready' || adultState === 'failed'}
		<div data-control>
			{#key adultKey}
				<Toggle
					label={m.settings_outputs_adult_label()}
					checked={adult}
					disabled={adultLock !== null || saving}
					data-testid={testid}
					onchange={(e) => void toggleAdult(e.currentTarget.checked)}
				/>
			{/key}
		</div>
	{/if}
	{#if Dialog}<Dialog open={asking} {title} {body} onanswer={(ok) => answer?.(ok)} />{/if}
</div>
