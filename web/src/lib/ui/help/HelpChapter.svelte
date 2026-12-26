<script lang="ts">
	// One help topic (§10.14.1). "Something's wrong" (`problem`) also says where the logs are and how
	// to report a problem. Links into the full guide open in a new tab and appear only when the build
	// names its repository; nothing is fetched until the user follows one.
	import { resolve } from '$app/paths';
	import { onMount } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { PAGE_BODY, PAGE_FRAME, PAGE_H1 } from '../layout/classes';
	import { PAGE_COLUMN, PAGE_INTRO } from '../layout/reading';
	import { CHAPTERS } from './chapters';
	import type { HelpSlug } from './slug';
	import { guideUrl, loadRepository } from './repository';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	interface Props {
		slug: HelpSlug;
	}
	let { slug }: Props = $props();
	const chapter = $derived(CHAPTERS[slug]);

	let repo = $state<string | null>(null);
	// The "What's this?" popover is the heaviest part (Bits UI), so the topic reads first and the
	// buttons appear when it has loaded.
	let TermHelp = $state<(typeof import('./TermHelp.svelte'))['default']>();
	onMount(() => {
		void import('./TermHelp.svelte').then(
			(mod) => (TermHelp = mod.default),
			() => {} // the topic says it all without them
		);
		void loadRepository().then(
			(r) => (repo = r),
			() => {}
		);
	});
	const logs = [
		() => m.help_problem_log_1(),
		() => m.help_problem_log_2(),
		() => m.help_problem_log_3()
	];
	const report = [
		() => m.help_problem_report_1(),
		() => m.help_problem_report_2(),
		() => m.help_problem_report_3()
	];

	pageTitle(() => chapter.title());
</script>

<div class={PAGE_FRAME} data-page-frame="">
	<div class={PAGE_BODY}>
		<div class={PAGE_COLUMN}>
			<a class="ls-focus target w-fit text-primary underline" href={resolve('/help')}
				>{m.help_back()}</a
			>
			<h1 class={PAGE_H1} tabindex="-1">{chapter.title()}</h1>
			<p class={PAGE_INTRO}>{chapter.lead()}</p>
			<ul class="flex list-disc flex-col gap-2 ps-4" data-testid="help-items">
				{#each chapter.items as item, i (i)}
					<li>
						<!-- A no-break space: the button never starts a line of its own. -->
						{item()}{#if TermHelp && chapter.terms?.[i]}&nbsp;<TermHelp
								term={chapter.terms[i]}
							/>{/if}
					</li>
				{/each}
			</ul>
			{#if chapter.note}<p class="text-muted-text">{chapter.note()}</p>{/if}
			{#if slug === 'problem'}
				<h2 class="text-title font-semibold">{m.help_problem_logs_title()}</h2>
				<ul class="flex list-disc flex-col gap-2 ps-4">
					{#each logs as item, i (i)}<li>{item()}</li>{/each}
				</ul>
				<h2 class="text-title font-semibold">{m.help_problem_report_title()}</h2>
				<ul class="flex list-disc flex-col gap-2 ps-4">
					{#each report as item, i (i)}<li>{item()}</li>{/each}
				</ul>
				{#if repo}
					<p>
						<!-- eslint-disable svelte/no-navigation-without-resolve -- an external https link to the build's repository (repository.ts) -->
						<a
							class="link ls-focus"
							href="{repo}/issues/new"
							target="_blank"
							rel="noopener noreferrer"
							data-testid="help-issue">{m.help_problem_issue()}</a
						>
						<!-- eslint-enable svelte/no-navigation-without-resolve -->
					</p>
				{/if}
			{/if}
			<p class="text-small text-muted-text">
				{#if repo}
					<!-- eslint-disable svelte/no-navigation-without-resolve -- an external https link to the build's repository (repository.ts) -->
					<a
						class="link ls-focus"
						href={guideUrl(repo, chapter.guide)}
						target="_blank"
						rel="noopener noreferrer"
						data-testid="help-guide">{m.help_guide()}</a
					>
					<!-- eslint-enable svelte/no-navigation-without-resolve -->
					{m.help_guide_note()}
				{:else}
					{m.help_guide_offline()}
				{/if}
			</p>
		</div>
	</div>
</div>
