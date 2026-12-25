<script lang="ts">
	// /help (§10.14.1): the topics by task, a search over them and the plain meaning of each term.
	// Everything is bundled text; nothing is fetched.
	import { m } from '$lib/paraglide/messages.js';
	import Input from '../fields/Input.svelte';
	import { PAGE_BODY, PAGE_FRAME, PAGE_H1 } from '../layout/classes';
	import { PAGE_COLUMN, PAGE_INTRO } from '../layout/reading';
	import { CHAPTER_ORDER, CHAPTERS } from './chapters';
	import { resolve } from '$app/paths';
	import { TERMS } from './terms';
	import { INDEX_TERMS } from './index-terms';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	let query = $state('');
	const needle = $derived(query.trim().toLowerCase());
	const has = (...parts: string[]) => !needle || parts.join(' ').toLowerCase().includes(needle);

	const chapters = $derived(
		CHAPTER_ORDER.filter((slug) => {
			const c = CHAPTERS[slug];
			return has(c.title(), c.lead(), ...c.items.map((i) => i()));
		})
	);
	// Every term: those a topic's "What's this?" explains (its "More in Help" lands on the entry's id),
	// then those no topic uses.
	const ALL = { ...TERMS, ...INDEX_TERMS };
	const terms = $derived(
		(Object.keys(ALL) as (keyof typeof ALL)[]).filter((k) => has(ALL[k].label(), ALL[k].text()))
	);

	pageTitle(() => m.help_title());
</script>

<div class={PAGE_FRAME} data-page-frame="">
	<div class={PAGE_BODY}>
		<div class={PAGE_COLUMN}>
			<header class="flex flex-col gap-2">
				<h1 class={PAGE_H1} tabindex="-1">{m.help_title()}</h1>
				<p class={PAGE_INTRO}>{m.help_lead()}</p>
			</header>
			<Input
				type="search"
				aria-label={m.help_search_label()}
				placeholder={m.help_search_placeholder()}
				bind:value={query}
			/>
			<p role="status" data-testid="help-none" class:sr-only={chapters.length || terms.length}>
				{!chapters.length && !terms.length ? m.help_none() : ''}
			</p>
			{#if chapters.length}
				<section class="flex flex-col gap-2" aria-labelledby="help-topics">
					<h2 id="help-topics" class="text-title font-semibold">{m.help_chapters()}</h2>
					<ul class="flex flex-col gap-2">
						{#each chapters as slug (slug)}
							<li>
								<a
									class="link ls-focus font-semibold"
									href="{resolve('/help')}/{slug}"
									data-testid="help-topic-{slug}">{CHAPTERS[slug].title()}</a
								>
								<span class="block text-muted-text">{CHAPTERS[slug].lead()}</span>
							</li>
						{/each}
					</ul>
				</section>
			{/if}
			{#if terms.length}
				<section class="flex flex-col gap-2" aria-labelledby="help-terms">
					<h2 id="help-terms" class="text-title font-semibold">{m.help_terms()}</h2>
					<dl class="flex flex-col gap-3">
						{#each terms as key (key)}
							<div id="term-{key}">
								<dt class="font-semibold">{ALL[key].label()}</dt>
								<dd class="max-w-(--prose-measure)">{ALL[key].text()}</dd>
							</div>
						{/each}
					</dl>
				</section>
			{/if}
			<p>
				<a class="link ls-focus" href="{resolve('/help')}/problem">{m.help_problem_link()}</a>
			</p>
		</div>
	</div>
</div>
