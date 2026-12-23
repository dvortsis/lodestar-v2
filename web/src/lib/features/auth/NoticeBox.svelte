<script lang="ts">
	// Loads the Legal Notice and shows it, with a loading line and a retry when it can't be
	// fetched. `notice` is bound so the form around it knows which version it showed. With `summary`
	// (setup and sign-in, owner §2.126) the short summary comes first, and a button opens the full
	// text under it. The two arrive together, so opening it loads nothing.
	import { tick } from 'svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import LegalNotice from './LegalNotice.svelte';
	import { fontsSettled, loadNotice, type LegalNotice as Notice } from './notice';

	interface Props {
		notice?: Notice | null;
		scroll?: boolean;
		/** See LegalNotice: 3 where a screen heading already names the notice. */
		level?: 2 | 3;
		summary?: boolean;
	}

	let { notice = $bindable(null), scroll = true, level = 2, summary = false }: Props = $props();
	const uid = $props.id();
	let open = $state(false);
	let full = $state<HTMLDivElement>();

	/** The text opens under its button, which may be the last thing in view: bring it in. */
	async function toggle() {
		open = !open;
		await tick();
		full?.scrollIntoView?.({ block: 'nearest' });
	}
	let failed = $state(false);
	let loading = false;

	async function load() {
		failed = false;
		loading = true;
		try {
			// Shown in its final font, so nothing reflows after it appears.
			const [loaded] = await Promise.all([loadNotice(), fontsSettled()]);
			notice = loaded;
		} catch {
			failed = true;
		} finally {
			loading = false;
		}
	}

	// On mount, and again whenever the form drops a stale notice.
	$effect(() => {
		if (!notice && !failed && !loading) void load();
	});
</script>

{#if notice}
	<!-- An answer without a summary shows the full text, never nothing. -->
	{@const short = summary && notice.summary}
	{#if short}
		<div class="flex flex-col gap-3">
			<p id="{uid}-intro" class="text-body text-base-content">{m.auth_notice_summary_intro()}</p>
			<LegalNotice
				text={short}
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
	{#if !short || open}
		<div bind:this={full}>
			<LegalNotice text={notice.text} label={m.auth_notice_label()} {scroll} {level} />
		</div>
	{/if}
{:else if failed}
	<Banner kind="error">
		{m.auth_notice_failed()}
		{#snippet action()}
			<Button variant="secondary" onclick={load}>{m.auth_notice_retry()}</Button>
		{/snippet}
	</Banner>
{:else}
	<!-- In a box, the loading line holds the box's height, so the page is about as tall before the
	     summary arrives as after. -->
	<p
		role="status"
		class={[
			'text-body text-muted-text',
			scroll && 'h-(--notice-max-height) rounded-box border border-base-300 p-4'
		]}
	>
		{m.auth_notice_loading()}
	</p>
{/if}
