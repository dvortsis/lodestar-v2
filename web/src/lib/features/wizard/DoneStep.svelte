<script lang="ts">
	// Step 9: what happens next (UI review U6, U7), where to go, and a link to Settings for
	// everything that was skipped. The live counts the panel points to sit below it (WizardPage).
	import { getContext } from 'svelte';
	import { resolve } from '$app/paths';
	import { m } from '$lib/paraglide/messages.js';
	import { IMPORT_GUIDE } from './guide';
	import { STEPS, type Progress } from './steps';

	let { progress }: { progress: Progress } = $props();

	const names = {
		network: () => m.wizard_step_network(),
		how: () => m.wizard_step_how(),
		intensity: () => m.wizard_step_intensity(),
		storage: () => m.wizard_step_storage(),
		download: () => m.wizard_step_download(),
		packs: () => m.wizard_step_packs(),
		blocklists: () => m.blocklists_wizard_title(),
		updates: () => m.wizard_step_updates(),
		done: () => m.wizard_step_done()
	};
	const skipped = $derived(STEPS.filter((s) => progress.skipped.includes(s.id)));
	// "Now" is about the running crawl: not while something holds it (WizardPage says what).
	const held = getContext<(() => boolean) | undefined>('wizard-held') ?? (() => false);
	const next: [() => string, () => string][] = [
		[m.wizard_next_now, m.wizard_next_now_text],
		[m.wizard_next_hour, m.wizard_next_hour_text],
		[m.wizard_next_days, m.wizard_next_days_text]
	];
</script>

<p class="text-body">{m.wizard_done_lead()}</p>
<section class="flex flex-col gap-2" aria-labelledby="wizard-next-title" data-testid="wizard-next">
	<h3 id="wizard-next-title" class="text-body-lg font-semibold">{m.wizard_next_title()}</h3>
	<ul class="flex list-disc flex-col gap-1 ps-4 text-body">
		{#each held() ? next.slice(1) : next as [when, what], i (i)}
			<li><strong class="font-semibold">{when()}</strong> {what()}</li>
		{/each}
	</ul>
	<p class="text-body" data-testid="wizard-next-import">
		{m.wizard_next_import()}
		<!-- eslint-disable svelte/no-navigation-without-resolve -- an external https link to the import guide -->
		<a class="link ls-focus" href={IMPORT_GUIDE} target="_blank" rel="noopener noreferrer"
			>{m.wizard_next_import_link()}<span class="sr-only"> {m.wizard_new_tab()}</span></a
		>
		<!-- eslint-enable svelte/no-navigation-without-resolve -->
	</p>
</section>
{#if progress.restart}
	<p class="text-body" data-testid="wizard-restart">{m.wizard_done_restart()}</p>
{/if}

{#if skipped.length}
	<section class="flex flex-col gap-2" data-testid="wizard-skipped">
		<h3 class="text-body-lg font-semibold">{m.wizard_done_skipped()}</h3>
		<ul class="flex flex-col gap-1 ps-4 text-body">
			{#each skipped as step (step.id)}
				<li class="list-disc">
					<a class="link ls-focus" href={resolve('/settings/[section]', { section: step.settings })}
						>{names[step.id]()}</a
					>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<div class="flex flex-wrap gap-3">
	<a class="btn btn-primary" href={resolve('/search')}>{m.auth_welcome_search()}</a>
	<a class="btn btn-ghost" href={resolve('/settings')}>{m.auth_welcome_settings()}</a>
</div>
