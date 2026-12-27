<script lang="ts">
	// Core rules, packs and the locked floor. A switch is a button that starts a change: its label
	// follows the server's `on`, never a local toggle. The floor has no control at all. Each rule is
	// named in plain words with its code beside it (I5), and the controls that loosen child safety
	// (turning a rule off, dropping a floor list's entries) use the danger style; what they send,
	// and the weakening flow they go through (§2.39), are unchanged.
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Badge from '$lib/ui/labels/Badge.svelte';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import { formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { part } from '$lib/ui/part/part';
	import { nameOf, textOf } from './names.svelte';
	import { coreSwitch, floorRemoval } from './ops';
	import RuleLabel from './RuleLabel.svelte';
	import type { Ask } from './types';
	import type { Overview } from './model.svelte';

	let { o, ask }: { o: Overview; ask: Ask } = $props();
	/** The torrents you marked as abuse are shown: they load on the press. */
	let mine = $state(false);
</script>

<section class="flex flex-col gap-3" aria-labelledby="filters-core-h">
	<h2 id="filters-core-h" class="text-body-lg font-semibold">{m.filters_core_heading()}</h2>
	<p class="text-muted-text">{m.filters_core_help()}</p>
	<ul class="flex flex-col gap-4" data-testid="filters-core">
		{#each o.core as r (r.id)}
			{@const name = nameOf(r.id)}
			<li class="flex flex-wrap items-center gap-3" data-testid="core-{r.id}">
				<RuleLabel id={r.id} />
				<Badge variant={r.on ? 'success' : 'warning'}
					>{r.on ? m.filters_state_on() : m.filters_state_off()}</Badge
				>
				{#if r.floor}
					<Badge>{m.filters_floor_locked()}</Badge>
				{:else}
					<Button
						dense
						variant={r.on ? 'danger' : 'secondary'}
						onclick={() =>
							ask(coreSwitch(r.id, !r.on), {
								title: m.filters_core_title({ name }),
								description: textOf(r.id) ?? undefined,
								danger: r.on,
								applyLabel: r.on
									? m.filters_core_apply_off({ name })
									: m.filters_core_apply_on({ name })
							})}
						data-testid="core-switch-{r.id}"
						>{r.on ? m.filters_core_turn_off({ name }) : m.filters_core_turn_on({ name })}</Button
					>
				{/if}
			</li>
		{/each}
	</ul>
	<p class="text-muted-text" data-testid="filters-cs1-count">
		{m.filters_cs1_count({ count: formatCount(o.cs1_entries, currentLocale()) })}
	</p>
	{#if mine}
		{#await part(import('./Marked.svelte')) then Marked}
			<Marked {o} {ask} />
		{/await}
	{:else if o.cs1_entries}
		<div>
			<Button onclick={() => (mine = true)} data-testid="filters-mine-show"
				>{m.filters_mine_show()}</Button
			>
		</div>
	{/if}
</section>

{#if o.pending_floor_removals.length}
	<section class="flex flex-col gap-3" aria-labelledby="filters-floor-h">
		<h2 id="filters-floor-h" class="text-body-lg font-semibold">{m.filters_pending_heading()}</h2>
		<p class="text-muted-text">{m.filters_pending_help()}</p>
		<ul class="flex flex-col gap-2">
			{#each o.pending_floor_removals as p (p.source)}
				<li class="flex flex-wrap items-center gap-3" data-testid="pending-{p.source}">
					<Mono wrap>{p.name}</Mono>
					<span data-testid="pending-count"
						>{m.filters_pending_entries({ count: formatCount(p.entries, currentLocale()) })}</span
					>
					<Button
						dense
						onclick={() =>
							ask(floorRemoval(p.source, false), { title: m.filters_pending_keep_title() })}
						>{m.filters_pending_keep()}</Button
					>
					<Button
						dense
						variant="danger"
						onclick={() =>
							ask(floorRemoval(p.source, true), {
								title: m.filters_pending_remove_title(),
								danger: true,
								applyLabel: m.filters_pending_remove()
							})}
						data-testid="pending-remove-{p.source}">{m.filters_pending_remove()}</Button
					>
				</li>
			{/each}
		</ul>
	</section>
{/if}

<!-- The packs load on demand, with what each hides behind its own door (runner, #469). -->
{#await part(import('./Packs.svelte')) then Packs}
	<Packs {o} {ask} />
{/await}
