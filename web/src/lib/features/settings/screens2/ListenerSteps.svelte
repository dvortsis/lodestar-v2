<script lang="ts">
	// Beside a connection test that can name a listener on this computer (a download client,
	// Torznab; X-sec-S6-18b): the step that approves the listener a test named, the approval in force
	// for the port the address reaches, and in a refusal that can't be told, what to do.
	import { tick, type Component } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import { loaded, part } from '$lib/ui/part/part';
	import { approvals, portOf, type NamedListener } from './listeners.svelte';
	import type { TestResult } from './TestButton.svelte';

	interface Props {
		/** The address on screen. */
		url: string;
		/** What the approval's button says where approving doesn't test again. */
		label?: string;
		/** What it says when the listener isn't the one named any more, or was named too long ago. */
		expired?: string;
	}
	let { url, label, expired }: Props = $props();

	let named = $state<NamedListener>();
	let again = $state<() => void>();
	let removing = $state(false);
	let problem = $state('');
	let line = $state<HTMLElement>();
	// The approval step, loaded only when a test names a listener.
	let Approval = $state<
		Component<{
			listener: NamedListener;
			onapproved: () => void;
			label?: string;
			expired?: string;
		}>
	>();

	$effect(() => {
		void approvals.load();
	});
	const approved = $derived(approvals.at(portOf(url)));

	/** A test's answer (`TestButton`'s `onresult`): the words to say in place of its own, if any. */
	export function take(r: TestResult | null, retest: () => void): string | void {
		named = r?.listener ?? undefined;
		again = retest;
		problem = '';
		// One a save took back goes from the screen.
		void approvals.refresh();
		if (named && !loaded(Approval))
			void part(import('./ListenerApproval.svelte')).then((c) => (Approval = c));
		if (r?.error?.code === 'listener_unverified') return m.settings_screen_listener_unverified();
	}

	async function remove(port: number) {
		removing = true;
		problem = (await approvals.remove(port)) ?? '';
		removing = false;
	}
</script>

{#if named && Approval}
	<!-- Another listener is another step: its tick starts clear. -->
	{#key `${named.port}:${named.id}`}
		<Approval
			listener={named}
			{label}
			{expired}
			onapproved={async () => {
				named = undefined;
				again?.();
				// The step is gone with its button: focus goes to the approval it made.
				await tick();
				line?.focus();
			}}
		/>
	{/key}
{/if}
{#if approved}
	<div class="flex flex-wrap items-center gap-3" data-testid="listener-approved">
		<p
			class="text-small text-muted-text wrap-anywhere"
			role="status"
			tabindex="-1"
			bind:this={line}
		>
			{m.settings_screen_listener_approved({
				account: approved.name ?? approved.id,
				port: String(approved.port)
			})}
		</p>
		<Button dense variant="danger" loading={removing} onclick={() => remove(approved.port)}
			>{m.settings_screen_listener_remove()}</Button
		>
	</div>
	{#if problem}<p class="text-small text-error" role="alert">{problem}</p>{/if}
{/if}
