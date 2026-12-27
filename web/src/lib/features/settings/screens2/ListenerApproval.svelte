<script lang="ts">
	// Approving the listener a connection test named (X-sec-S6-18b): another account on this computer
	// listens where the app was tested, so Lodestar sent nothing. Approving it lets credentials go
	// there, so it takes a tick that says who runs the app, and the password every time.
	import { ApiError, api } from '$lib/api/client';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import IconWarning from '~icons/ph/warning-bold';
	import { approvals, type NamedListener } from './listeners.svelte';

	interface Props {
		listener: NamedListener;
		/** Runs once it's approved: the test again. */
		onapproved: () => void;
		/** What the button says where approving doesn't test again. */
		label?: string;
	}
	let { listener, onapproved, label = m.settings_screen_listener_approve() }: Props = $props();

	const program = $derived(listener.kind === 'program');
	// The account's name where the system has one, else its id; a program's path.
	const who = $derived(listener.name ?? listener.id);
	// As the server gives it, in UTC: `2026-12-16 09:45:38 UTC`, to match against Task Manager. A
	// shared date formatter here would regroup chunks every route loads.
	const started = $derived(
		listener.started ? `${listener.started.replace('T', ' ').replace(/Z$/, '')} UTC` : ''
	);

	let checked = $state(false);
	let password = $state('');
	let busy = $state(false);
	let problem = $state('');

	async function approve() {
		busy = true;
		problem = '';
		try {
			const kept = await api.post('/settings/listener/approve', {
				body: { port: listener.port, listener_id: listener.id, password }
			});
			approvals.add(kept);
			password = '';
			onapproved();
		} catch (e) {
			problem =
				e instanceof ApiError && e.code === 'listener_changed'
					? m.settings_screen_listener_changed()
					: e instanceof ApiError && e.code === 'listener_unverified'
						? m.settings_screen_listener_unverified()
						: e instanceof Error && e.message
							? e.message
							: m.settings_screen_test_unreachable();
		} finally {
			busy = false;
		}
	}
</script>

<section
	class="flex flex-col gap-3 rounded-box border border-warning p-4"
	aria-labelledby="listener-title-{listener.port}"
	data-testid="listener-approval"
>
	<h3
		id="listener-title-{listener.port}"
		class="inline-flex items-center gap-1 text-body font-semibold"
	>
		<IconWarning class="size-(--icon-size-row) shrink-0 text-warning" aria-hidden="true" />
		{m.settings_screen_listener_title()}
	</h3>
	<p class="text-body">
		{#if program}
			{m.settings_screen_listener_program({
				path: who,
				pid: String(listener.pid ?? ''),
				started,
				session: String(listener.session ?? '')
			})}
		{:else}
			{m.settings_screen_listener_account({ account: who, port: String(listener.port) })}
		{/if}
	</p>
	<Checkbox
		label={program
			? m.settings_screen_listener_check_program({ path: who })
			: m.settings_screen_listener_check_account({ account: who })}
		bind:checked
		data-testid="listener-check"
	/>
	<Field label={m.settings_screen_listener_password()} error={problem || undefined}>
		{#snippet children(cp)}
			<Input
				{...cp}
				type="password"
				autocomplete="current-password"
				spellcheck={false}
				bind:value={password}
				data-testid="listener-password"
			/>
		{/snippet}
	</Field>
	<div>
		<Button
			onclick={approve}
			loading={busy}
			disabled={!checked || password === '' || busy}
			data-testid="listener-approve">{label}</Button
		>
	</div>
</section>
