<script lang="ts">
	// The 18+ confirmation for adult torrents in an output (§20.9): the same question "Show adult
	// content" asks (B17), worded for that output. Focus starts on Cancel (§10.10.7).
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Dialog from '$lib/ui/overlays/Dialog.svelte';

	interface Props {
		open?: boolean;
		title: string;
		body: string;
		onanswer: (ok: boolean) => void;
	}
	let { open = $bindable(false), title, body, onanswer }: Props = $props();
	let cancelEl = $state<HTMLElement | null>(null);
</script>

<Dialog
	bind:open
	{title}
	closeLabel={m.settings_outputs_dialog_close()}
	onOpenChange={(next) => !next && onanswer(false)}
	initialFocus={() => cancelEl?.querySelector('button')}
>
	<div class="flex flex-col gap-3" data-testid="outputs-adult-confirm">
		<p>{body}</p>
		<p class="font-medium">{m.settings_outputs_adult_age()}</p>
	</div>
	{#snippet footer()}
		<span bind:this={cancelEl} class="contents">
			<Button onclick={() => onanswer(false)} data-testid="outputs-adult-cancel">
				{m.settings_outputs_adult_cancel()}
			</Button>
		</span>
		<Button variant="primary" onclick={() => onanswer(true)} data-testid="outputs-adult-include">
			{m.settings_outputs_adult_confirm()}
		</Button>
	{/snippet}
</Dialog>
