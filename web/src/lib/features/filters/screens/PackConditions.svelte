<script lang="ts">
	// The pack conditions the server reports (`pack_conditions`, `packs_seeded_over_rules`), as one
	// warning at the top of Filters & Safety: each condition in plain words, with rules named as the
	// screen names them, and a code this screen doesn't know shown as it came. Loaded only when
	// there's something to report.
	import { m } from '$lib/paraglide/messages.js';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import { formatDate } from '$lib/format';
	import { currentLocale, displayTimeZone } from '$lib/i18n/locale.svelte';
	import { named, nameOf } from './names.svelte';
	import { conditionLines, type ConditionLine } from './pack-conditions';
	import type { Overview } from './model.svelte';

	let { o }: { o: Overview } = $props();

	const lines = $derived(conditionLines(o.pack_conditions, o.packs_seeded_over_rules));
	const interim = $derived(
		lines.some((l) => l.kind === 'lost' || l.kind === 'skipped' || l.kind === 'unknown')
	);
	const ruleName = (id: string) => (named(id) ? `${nameOf(id)} (${id})` : id);

	function text(l: ConditionLine): string {
		switch (l.kind) {
			case 'lost':
				return m.filters_pack_condition_lost();
			case 'row':
				return m.filters_pack_condition_row();
			case 'differ':
				return m.filters_pack_condition_differ();
			case 'marker':
				return m.filters_pack_condition_marker();
			case 'shadow':
				return m.filters_pack_condition_shadow();
			case 'review':
				return m.filters_pack_condition_review();
			case 'sp4_numbers':
				return m.filters_pack_condition_sp4_numbers();
			case 'downgrade':
				return m.filters_pack_condition_downgrade({ rule: ruleName(l.rule) });
			case 'skipped':
				return m.filters_pack_condition_skipped({ rule: ruleName(l.rule) });
			case 'narrowed':
				return m.filters_pack_condition_narrowed({ rule: ruleName(l.rule) });
			case 'unknown':
				return m.filters_pack_condition_unknown({ rule: ruleName(l.rule) });
			case 'override':
				return m.filters_pack_condition_override({ rule: ruleName(l.rule) });
			case 'sp4_row':
				return m.filters_pack_condition_sp4_row({ row: l.row });
			case 'seeded':
				return m.filters_pack_condition_seeded({
					date: formatDate(l.at, currentLocale(), { timeZone: displayTimeZone() })
				});
			case 'other':
				return m.filters_pack_condition_other();
		}
	}
</script>

{#if lines.length}
	<div data-testid="filters-pack-conditions">
		<Banner kind="warning" title={m.filters_pack_conditions_heading()}>
			<ul class="flex flex-col gap-1">
				{#each lines as l, i (i)}
					<li data-testid="pack-condition-{l.kind}">
						{text(l)}
						{#if l.kind === 'other'}<Mono wrap>{l.code}</Mono>{/if}
					</li>
				{/each}
			</ul>
			{#if interim}
				<p class="mt-2 text-small text-muted-text" data-testid="pack-conditions-interim">
					{m.filters_pack_conditions_interim()}
				</p>
			{/if}
		</Banner>
	</div>
{/if}
