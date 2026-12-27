// The stage pages against the overview (UI review 2026-11-13, 03-q). Which numbers should agree comes
// from docs/metrics.md and was checked by reading the server (crates/api/src/insights.rs and
// insights/stages.rs): discover `harvested` = tile Discover (cohort first harvests, approximate),
// fetch `fetched` = tile Fetch, understand `stored` = tile Understand, index `searchable` = tile
// Index. This test guards the client side of that: each page's KPI is built from the same field the
// tile shows, and both display the same text (the tile's exact count, the page's formatter).
// The tiles also equal the overview's own sections where those count the same thing: Discover the
// funnel's Harvested, Index the total Movement splits, Serve the Serve section's searches. Fetch and
// Understand count by event time and the funnel by discovery cohort, so they aren't compared.
import { render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { setLocale } from '$lib/paraglide/runtime.js';
import Funnel from '../overview/Funnel.svelte';
import Movement from '../overview/Movement.svelte';
import ServePanel from '../overview/ServePanel.svelte';
import StatusRow from '../overview/StatusRow.svelte';
import { overviewFixture } from '../overview/fixtures';
import { discoverFixture, fetchFixture, indexFixture, understandFixture } from './fixtures';
import { formatMetric, mapDiscover, mapFetch, mapIndex, mapUnderstand, type Metric } from './model';

const o = overviewFixture({
	stages: { discover: 91_234, fetch: 41_077, index: 1_234_567, serve: null, understand: 40_012 }
});
const find = (list: Metric[], key: string) => list.find((x) => x.key === key)!;
const shown = (stage: string) => screen.getByTestId(`insights-stage-${stage}-exact`).textContent;

afterEach(() => {
	vi.unstubAllGlobals();
	setLocale('en', { reload: false });
});

describe('stage KPIs show what the overview tiles show', () => {
	it.each(['en', 'zh'] as const)('discover, fetch, understand and index in %s', (locale) => {
		setLocale(locale, { reload: false });
		render(StatusRow, { overview: o, onjump: () => {} });
		const rows: [string, Metric][] = [
			[
				'discover',
				find(
					mapDiscover(
						discoverFixture({ kpi: { ...discoverFixture().kpi, harvested: o.stages.discover } })
					).kpis,
					'harvested'
				)
			],
			[
				'fetch',
				find(
					mapFetch(fetchFixture({ kpi: { ...fetchFixture().kpi, fetched: o.stages.fetch! } })).kpis,
					'fetched'
				)
			],
			[
				'understand',
				find(
					mapUnderstand(
						understandFixture({ kpi: { ...understandFixture().kpi, stored: o.stages.understand } })
					).kpis,
					'stored'
				)
			],
			[
				'index',
				find(
					mapIndex(indexFixture({ kpi: { ...indexFixture().kpi, searchable: o.stages.index } }))
						.kpis,
					'searchable'
				)
			]
		];
		for (const [stage, x] of rows) expect(formatMetric(x, x.value, locale)).toBe(shown(stage));
	});

	it('the Discover figure is approximate and the Index one is a snapshot, as the tile says', () => {
		expect(find(mapDiscover(discoverFixture()).kpis, 'harvested').approx).toBe(true);
		expect(find(mapIndex(indexFixture()).kpis, 'searchable').snapshot).toBe(true);
	});
});

describe('the tiles show what the sections they link to show', () => {
	// One response, with Serve counted: the same figures in both places.
	const all = overviewFixture({
		stages: { ...o.stages, serve: 8642 },
		serve: { ...o.serve, searches: 8642 }
	});
	const props = { overview: all, query: { range: '7d', compare: false } as const, rangeText: 'x' };
	const digits = (s: string | null | undefined) => Number(s!.replace(/\D/g, ''));

	it.each(['en', 'zh'] as const)('in %s', (locale) => {
		vi.stubGlobal(
			'ResizeObserver',
			class {
				observe() {}
				unobserve() {}
				disconnect() {}
			}
		);
		setLocale(locale, { reload: false });
		render(StatusRow, { overview: all, onjump: () => {} });
		render(Funnel, props);
		render(Movement, props);
		render(ServePanel, { serve: all.serve, query: props.query });
		const at = (id: string) => screen.getByTestId(id).textContent;
		// The tile counts keys before they're stored, so it carries "≈"; a cohort's own count is exact.
		expect(digits(shown('discover'))).toBe(digits(at('insights-funnel-harvested-value')));
		expect(digits(shown('index'))).toBe(
			digits(at('insights-kpi-crawled')) + digits(at('insights-kpi-imported'))
		);
		expect(shown('serve')).toBe(at('insights-serve-searches-value'));
	});
});
