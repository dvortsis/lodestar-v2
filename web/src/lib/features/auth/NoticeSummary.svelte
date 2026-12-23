<script lang="ts">
	// The Legal Notice in setup and at sign-in (owner §2.126): its short summary first, and a button
	// that opens the full text under it. The two arrive together, so opening it loads nothing.
	import { tick } from 'svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import LegalNotice from './LegalNotice.svelte';
	import type { LegalNotice as Notice } from './notice';

	interface Props {
		notice: Notice;
		/** See LegalNotice. */
		level: 2 | 3;
	}

	let { notice, level }: Props = $props();
	const uid = $props.id();
	let open = $state(false);
	let full = $state<HTMLDivElement>();

	/** The text opens under its button, which may be the last thing in view: bring it in. */
	async function toggle() {
		open = !open;
		await tick();
		full?.scrollIntoView?.({ block: 'nearest' });
	}
</script>

{#if notice.summary}
	<div class="flex flex-col gap-3">
		<p id="{uid}-intro" class="text-body text-base-content">{m.auth_notice_summary_intro()}</p>
		<LegalNotice
			text={notice.summary}
			label={m.auth_notice_summary_label()}
			describedby="{uid}-intro"
			scroll={false}
			summary
		/>
	</div>
	<!-- Its words say whether the text is open, so it has no `aria-expanded` to say it twice. -->
	<Button onclick={toggle}>
		{open ? m.auth_notice_full_hide() : m.auth_notice_full_show()}
	</Button>
{/if}
<!-- An answer without a summary shows the full text, never nothing. -->
{#if !notice.summary || open}
	<div bind:this={full}>
		<LegalNotice text={notice.text} label={m.auth_notice_label()} {level} />
	</div>
{/if}
