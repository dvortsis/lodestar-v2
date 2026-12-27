import { cleanup, render, screen } from '@testing-library/svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

afterEach(() => vi.unstubAllGlobals());
import {
	formatCompact,
	formatCount,
	formatDelta,
	formatLatency,
	formatPercent,
	formatSpan
} from '$lib/format';
import { setLocale } from '$lib/paraglide/runtime.js';
import Exceptions from './Exceptions.svelte';
import Funnel from './Funnel.svelte';
import {
	COMPARE_KPI,
	dataFsException,
	IMPORT_ANNOTATIONS,
	overviewFixture,
	portsException
} from './fixtures';
import ImportMarkers from './ImportMarkers.svelte';
import { healthNow, healthWords } from './health';
import { importText } from './imports';
import Movement from './Movement.svelte';
import PrintReport from '../print/PrintReport.svelte';
import ContextBar from './ContextBar.svelte';
import Segments from './Segments.svelte';
import ServePanel from './ServePanel.svelte';
import StatusRow from './StatusRow.svelte';
import type { InsightsQuery } from './query';

const q: InsightsQuery = { range: '7d', compare: false };
const o = overviewFixture();
const withDeltas = { ...o.kpi, ...COMPARE_KPI };
const row = (over: Partial<typeof o> = {}) =>
	render(StatusRow, { overview: { ...o, ...over }, onjump: () => {} });
const text = (id: string) => screen.getByTestId(id).textContent?.trim();
const approx = (s: string) => `≈\u00a0${s}`;

describe('every number is a response field through a formatter', () => {
	it('the five tiles', () => {
		row();
		expect(text('insights-stage-discover-value')).toBe(approx(formatCompact(o.stages.discover)));
		expect(text('insights-stage-fetch-value')).toBe(formatCompact(o.stages.fetch));
		expect(text('insights-stage-index-exact')).toBe(formatCount(o.stages.index));
		expect(text('insights-stage-discover-exact')).toBe(approx(formatCount(o.stages.discover)));
		// A null is a dash with an accessible name, never 0.
		expect(text('insights-stage-serve-value')).toBe('—');
		expect(screen.getByTestId('insights-stage-serve').textContent).toContain('Not measured yet');
	});

	it('each tile labels its time base', () => {
		row();
		expect(text('insights-stage-index-base')).toBe('Right now');
		expect(text('insights-stage-discover-base')).toBe('By first harvest');
		expect(text('insights-stage-fetch-base')).toBe('In this range');
	});

	it('a tile is a link whose name says what it shows and where it goes', () => {
		row();
		const names = screen
			.getAllByRole('link')
			.map((a) => a.textContent!.replace(/\s+/g, ' ').trim());
		expect(names).toHaveLength(5);
		expect(names[0]).toMatch(
			/^Discover .*91,234 Unique keys harvested .*Go to Where torrents are lost$/
		);
		expect(names[1]).toMatch(/^Fetch .*Go to Where torrents are lost$/);
		expect(names[3]).toMatch(/^Index .*1,234,567 Searchable torrents .*Go to Movement$/);
	});

	it('names why search is off', () => {
		row({ stages: { ...o.stages, index: null } });
		expect(screen.getByTestId('insights-stage-index').textContent).toContain('Search is off');
	});

	it('the figures that go with a stage', () => {
		row({ kpi: withDeltas });
		const k = withDeltas;
		expect(text('insights-kpi-searchable-delta')).toContain(
			formatDelta(k.searchable_delta, 'en', 'compact')
		);
		expect(text('insights-kpi-new-value')).toBe(formatCompact(k.new_searchable));
		expect(text('insights-kpi-yield-value')).toBe(formatPercent(k.yield, 'en', 1));
		expect(text('insights-kpi-yield-delta')).toBe(
			`${formatDelta(k.yield_delta, 'en', 'points')} points vs previous period`
		);
		expect(text('insights-kpi-time-value')).toBe(
			formatSpan({ value: k.time_to_searchable_p50_s, approx: true })
		);
		expect(text('insights-kpi-time-p95-value')).toBe(
			formatSpan({ value: k.time_to_searchable_p95_s, approx: true })
		);
	});

	it('shows yield and time as a dash with a reason when no cohort is final, and no deltas without compare', () => {
		const kpi = {
			...o.kpi,
			yield: null,
			yield_delta: null,
			time_to_searchable_p50_s: null,
			time_to_searchable_p95_s: null,
			searchable_delta: null,
			new_searchable_delta: null
		};
		row({ kpi });
		expect(text('insights-kpi-yield-value')).toBe('—');
		expect(text('insights-kpi-yield-none')).toBe('No completed cohorts yet');
		expect(text('insights-kpi-time-value')).toBe('—');
		expect(text('insights-kpi-time-none')).toBe('No completed cohorts yet');
		expect(screen.queryByTestId('insights-kpi-searchable-delta')).toBeNull();
		expect(screen.queryByTestId('insights-kpi-new-delta')).toBeNull();
	});

	it('keeps a real zero', () => {
		row({ kpi: { ...o.kpi, new_searchable: 0 } });
		expect(text('insights-kpi-new-value')).toBe('0');
	});

	it('shows health as icon and text beside Pause, and in words on the printed page', () => {
		vi.stubGlobal(
			'ResizeObserver',
			class {
				observe() {}
				unobserve() {}
				disconnect() {}
			}
		);
		vi.stubGlobal('matchMedia', () => ({
			matches: false,
			addEventListener() {},
			removeEventListener() {}
		}));
		const health = { state: 'degraded', reason: 'index_lag' } as const;
		const none = () => {};
		const { unmount } = render(ContextBar, {
			query: q,
			tz: 'UTC',
			updatedAt: o.updated_at,
			crawler: undefined,
			health,
			busy: undefined,
			crawlerError: undefined,
			fieldError: undefined,
			onrange: none,
			oncustom: none,
			oncompare: none,
			onpause: none,
			onresume: none,
			onintensity: none
		});
		expect(text('insights-health-state')).toBe('Degraded');
		expect(text('insights-health-reason')).toBe('The search index is behind.');
		expect(screen.getByTestId('insights-health').querySelector('svg')).not.toBeNull();
		unmount();
		render(PrintReport, { rangeText: 'the last 7 days', compare: false, tz: 'UTC', health });
		expect(text('insights-print-health')).toBe('Health: Degraded · The search index is behind.');
	});

	it("lets the crawler's own answer decide whether it's paused", () => {
		const running = { state: 'running', reason: null } as const;
		const paused = { state: 'paused', reason: 'paused' } as const;
		const behind = { state: 'degraded', reason: 'index_lag' } as const;
		const on = { paused: false, state: 'running' } as const;
		const off = { paused: true, state: 'paused' } as const;
		const held = { paused: false, state: 'vpn_down' } as const;
		for (const h of [running, behind]) {
			expect(healthNow(h, off).state).toBe('paused');
			expect(healthNow(h, held).state).toBe('paused');
			expect(healthNow(h, on)).toBe(h);
			expect(healthNow(h, undefined)).toBe(h);
		}
		expect(healthNow(paused, on)).toEqual(running);
		expect(healthNow(paused, held)).toBe(paused);
		// A first crawl that hasn't started is neither.
		const waits = { paused: false, state: 'waiting' } as const;
		for (const h of [running, behind, paused])
			expect(healthWords(healthNow(h, waits))).toEqual({ state: 'Not started' });
	});

	it('gives a reason only where it adds to the state', () => {
		expect(healthWords({ state: 'paused', reason: 'paused' })).toEqual({ state: 'Paused' });
		// One this build doesn't know is shown as it came.
		expect(healthWords({ state: 'degraded', reason: 'new_one' }).reason).toBe('new_one');
	});

	it('funnel: counts, the server conversion, cohort and loss figures', () => {
		render(Funnel, { overview: o, query: q, rangeText: 'the last 7 days' });
		const t = o.funnel_total;
		expect(text('insights-funnel-stored-value')).toBe(formatCount(t.stages.stored));
		expect(text('insights-funnel-stored-sub')).toContain(
			formatPercent(t.conversion.stored, 'en', 1)
		);
		expect(text('insights-funnel-harvested-value')).toBe(formatCount(t.stages.harvested));
		expect(screen.queryByTestId('insights-funnel-harvested-sub')).toBeNull();
		// Cohort rows read in words, from the cohort's own fields (P10).
		const c = o.funnel[1]!;
		expect(text(`insights-cohort-${c.cohort}-value`)).toBe(
			`${formatCount(c.stages.harvested)} harvested, ${formatCount(c.stages.searchable)} searchable`
		);
		expect(text('insights-funnel-complete')).toContain(
			`${formatCount(t.final_cohorts)} of ${formatCount(t.cohorts)} cohorts complete`
		);
		expect(text('insights-loss-no_peers-value')).toBe(formatCount(t.losses.no_peers));
		expect(text('insights-loss-no_peers-sub')).toBe(formatPercent(t.loss_share.no_peers, 'en', 0));
		// A reason that lost nothing is not listed.
		expect(screen.queryByTestId('insights-loss-refused')).toBeNull();
	});

	it('funnel: "of the stage before" is said once, not on every row (I26)', () => {
		render(Funnel, { overview: o, query: q, rangeText: 'x' });
		expect(text('insights-funnel-conversion-note')).toBe('Each percentage is of the stage before.');
		expect(text('insights-funnel-stored-sub')).toBe(
			formatPercent(o.funnel_total.conversion.stored, 'en', 1)
		);
		const said = screen.getByTestId('insights-funnel-panel').textContent!.split('stage before');
		expect(said.length - 1).toBe(1);
	});

	it('funnel: losses are sorted bars on one scale, not a one-colour stacked bar (I20)', () => {
		render(Funnel, { overview: o, query: q, rangeText: 'x' });
		expect(screen.queryByTestId('insights-losses-bar')).toBeNull();
		const rows = [...screen.getByTestId('insights-loss').querySelectorAll('li')];
		expect(rows.map((r) => r.dataset.testid)).toEqual([
			'insights-loss-no_peers',
			'insights-loss-timed_out',
			'insights-loss-gave_up'
		]);
		const width = (r: string) =>
			screen.getByTestId(`insights-loss-${r}`).querySelector<HTMLElement>('.ins-fill')!.style.width;
		expect([width('no_peers'), width('timed_out'), width('gave_up')]).toEqual([
			'100%',
			'50%',
			`${(1000 / 6000) * 100}%`
		]);
	});

	it('funnel: an incomplete cohort is hatched and labelled', () => {
		render(Funnel, { overview: o, query: q, rangeText: 'x' });
		const open = o.funnel.find((c) => !c.final)!;
		const row = screen.getByTestId(`insights-cohort-${open.cohort}`);
		expect(row.textContent).toContain('Incomplete');
		expect(row.querySelector('rect[fill="url(#ins-hatch)"]')).not.toBeNull();
		const done = o.funnel.find((c) => c.final)!;
		const solid = screen.getByTestId(`insights-cohort-${done.cohort}`);
		expect(solid.textContent).not.toContain('Incomplete');
		expect(solid.querySelector('rect')).toBeNull();
	});

	it('funnel: drill-throughs carry the range and the reason', () => {
		render(Funnel, { overview: o, query: { range: '30d', compare: false }, rangeText: 'x' });
		const hrefs = (id: string) => screen.getByTestId(id).querySelector('a')!.getAttribute('href');
		expect(hrefs('insights-funnel-fetched')).toBe('/insights/fetch?range=30d');
		expect(hrefs('insights-funnel-searchable')).toBe('/insights/index?range=30d');
		expect(hrefs('insights-loss-timed_out')).toBe('/insights/fetch?range=30d&reason=timed_out');
	});

	it('segments: group and type bars use the category colours (I20)', () => {
		render(Segments, { segments: o.segments, query: q, rangeText: 'x' });
		const fill = (id: string) =>
			screen.getByTestId(id).querySelector<HTMLElement>('.ins-fill')!.style.backgroundColor;
		expect(fill('insights-group-video')).toBe('var(--data-1)');
		expect(fill('insights-group-audio')).toBe('var(--data-2)');
		expect(fill('insights-group-unclassified')).toBe('var(--data-other)');
		expect(fill('insights-type-movie')).toBe('var(--data-1)');
		expect(fill('insights-type-music')).toBe('var(--data-2)');
		// Yield by source is not a category: the default series colour.
		expect(fill('insights-source-dht')).toBe('');
	});

	it('segments: says what the bars leave out against New searchable (I27)', () => {
		render(Segments, { segments: o.segments, query: q, rangeText: 'x' });
		expect(text('insights-segments-excluded')).toBe(
			'While adult content is hidden, adult torrents are left out of these bars, so they can add up to less than New searchable.'
		);
	});

	it('segments: counts and yields, links, and no link for unclassified', () => {
		render(Segments, { segments: o.segments, query: q, rangeText: 'x' });
		expect(text('insights-group-video-value')).toBe(formatCount(5500));
		expect(text('insights-source-dht-value')).toBe(formatPercent(0.4429, 'en', 1));
		const link = (id: string) => screen.getByTestId(id).querySelector('a');
		expect(decodeURIComponent(link('insights-group-video')!.getAttribute('href')!)).toBe(
			'/search?q=type:movie,tv,video discovered:<7d'
		);
		expect(link('insights-group-unclassified')).toBeNull();
		expect(link('insights-type-unclassified')).toBeNull();
		expect(link('insights-source-dht')!.getAttribute('href')).toBe('/insights/discover?range=7d');
		expect(text('insights-segments-note')).toContain('Search total can differ');
	});

	it('segments: no adult row unless the server sent one', () => {
		render(Segments, { segments: o.segments, query: q, rangeText: 'x' });
		expect(screen.queryByTestId('insights-group-adult')).toBeNull();
	});

	it('serve: every null is a dash with "Not measured yet"', () => {
		render(ServePanel, { serve: o.serve, query: q });
		for (const id of ['searches', 'zero', 'latency', 'alerts', 'sends']) {
			expect(text(`insights-serve-${id}-value`)).toBe('—');
		}
		expect(screen.getByTestId('insights-serve').textContent).toContain('Not measured yet');
		expect(screen.getByTestId('insights-serve-zero-link').getAttribute('href')).toBe(
			'/insights/serve?range=7d'
		);
	});

	it('serve: formats real values', () => {
		const serve = {
			searches: 1234,
			zero_result_rate: 0.123,
			latency_p95_ms: 45,
			alerts_fired: 0,
			sends: 7
		};
		render(ServePanel, { serve, query: q });
		expect(text('insights-serve-searches-value')).toBe(formatCount(1234));
		expect(text('insights-serve-zero-value')).toBe(formatPercent(0.123, 'en', 1));
		expect(text('insights-serve-latency-value')).toBe(formatLatency({ value: 45, approx: true }));
		expect(text('insights-serve-alerts-value')).toBe('0');
	});
});

describe('Exceptions', () => {
	it('lists errors first with a message per kind, formatted values and fix links', () => {
		render(Exceptions, { exceptions: o.exceptions });
		const rows = screen.getByTestId('insights-exceptions').querySelectorAll('li');
		expect(rows[0]!.getAttribute('data-severity')).toBe('error');
		expect(rows[0]!.textContent).toContain(formatSpan(95));
		expect(rows[1]!.textContent).toContain(formatCount(4242));
		expect(screen.getByTestId('insights-exception-index_lag-fix').getAttribute('href')).toBe(
			'/insights/index'
		);
		expect(screen.getByTestId('insights-exception-cohort_stalled-fix').getAttribute('href')).toBe(
			'/settings/crawler'
		);
	});

	it.each([
		['unraid_user_share', /Unraid's user share[\s\S]*\/mnt\/cache\/appdata\/lodestar/],
		['fuse', /FUSE filesystem[\s\S]*local disk/],
		['network', /network or shared-folder filesystem[\s\S]*local disk/]
	] as const)('words a %s data folder by its kind, with the guide fix', (kind, text) => {
		render(Exceptions, { exceptions: [dataFsException(kind, 'fuse.shfs')] });
		const row = screen.getByTestId('insights-exception-data_filesystem');
		expect(row.textContent).toMatch(text);
		expect(row.textContent).not.toContain('Needs attention');
		// The mount's type is a detail line, not part of the sentence.
		expect(screen.getByTestId('insights-exception-data_filesystem-fs-type').textContent).toContain(
			'fuse.shfs'
		);
		const fix = screen.getByTestId('insights-exception-data_filesystem-fix');
		expect(fix.getAttribute('href')).toBe(
			'https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/04-install-on-windows-and-linux.md#46-fix-a-data-folder-warning'
		);
	});

	it('words the exceptions generically when their detail object is missing', () => {
		const fs = { ...dataFsException('fuse'), filesystem: undefined };
		const ports = { ...portsException(null), ports: undefined };
		render(Exceptions, { exceptions: [fs, ports] });
		expect(screen.getByTestId('insights-exception-data_filesystem').textContent).toContain(
			"filesystem that's slow or unsafe for the database"
		);
		expect(screen.getByTestId('insights-exception-ephemeral_ports').textContent).toContain(
			'too few ports left'
		);
		expect(document.body.textContent).not.toContain('Needs attention');
	});

	it('opens the guide in a new tab, safely, and says so', () => {
		render(Exceptions, { exceptions: [dataFsException('fuse')] });
		const a = screen.getByTestId('insights-exception-data_filesystem-fix');
		expect(a.getAttribute('target')).toBe('_blank');
		expect(a.getAttribute('rel')).toBe('noopener noreferrer');
		expect(a.textContent).toContain('(opens in a new tab)');
	});

	it('shows no filesystem type line when the mount type is unknown', () => {
		render(Exceptions, { exceptions: [dataFsException('network')] });
		expect(screen.queryByTestId('insights-exception-data_filesystem-fs-type')).toBeNull();
	});

	it('gives the netsh command for the ports exception, from its fix fields', () => {
		render(Exceptions, { exceptions: [portsException({ start: 10000, count: 55000 }, 'ipv6')] });
		const row = screen.getByTestId('insights-exception-ephemeral_ports');
		expect(row.textContent).toContain('Lodestar and the rest of this PC need about 4,500');
		expect(row.textContent).toContain('administrator');
		expect(screen.getByTestId('insights-exception-ephemeral_ports-netsh').textContent).toBe(
			'netsh int ipv6 set dynamicport tcp start=10000 num=55000'
		);
		expect(screen.getByTestId('insights-exception-ephemeral_ports-fix').getAttribute('href')).toBe(
			'https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/04-install-on-windows-and-linux.md#47-fix-the-windows-port-warning'
		);
	});

	it('joins the ports sentences as each language spaces them', () => {
		render(Exceptions, { exceptions: [portsException({ start: 10000, count: 55000 }, 'ipv4')] });
		expect(screen.getByTestId('insights-exception-ephemeral_ports').textContent).toMatch(
			/need about 4,500\. To fix it, run this/
		);
		cleanup();
		render(Exceptions, { exceptions: [portsException(null)] });
		expect(screen.getByTestId('insights-exception-ephemeral_ports').textContent).toMatch(
			/need about [\d,]+\. No port range/
		);
		cleanup();
		setLocale('zh', { reload: false });
		try {
			render(Exceptions, { exceptions: [portsException({ start: 10000, count: 55000 }, 'ipv4')] });
			expect(screen.getByTestId('insights-exception-ephemeral_ports').textContent).toMatch(
				/个。要修复此问题/
			);
			cleanup();
			render(Exceptions, { exceptions: [portsException(null)] });
			expect(screen.getByTestId('insights-exception-ephemeral_ports').textContent).toMatch(
				/个。没有足够大的端口范围/
			);
		} finally {
			setLocale('en', { reload: false });
		}
	});

	it('says to lower the intensity when no port range is large enough', () => {
		render(Exceptions, { exceptions: [portsException(null)] });
		const row = screen.getByTestId('insights-exception-ephemeral_ports');
		expect(row.textContent).toContain(
			"lower the crawler's intensity in Settings, then restart Lodestar"
		);
		expect(screen.queryByTestId('insights-exception-ephemeral_ports-netsh')).toBeNull();
	});

	it('names unreadable filter rows and links to Filters & Safety', () => {
		render(Exceptions, {
			exceptions: [
				{
					kind: 'filter_rows_unreadable',
					severity: 'error',
					since: 1,
					unit: 'rows',
					value: 2,
					rows: ['C-2', 'U-3'],
					fix: { kind: 'settings', target: 'filters' }
				}
			]
		});
		const row = screen.getByTestId('insights-exception-filter_rows_unreadable');
		expect(row.textContent).toContain("Saved filter rows that can't be read: 2 (C-2, U-3)");
		expect(
			screen.getByTestId('insights-exception-filter_rows_unreadable-fix').getAttribute('href')
		).toBe('/settings/filters');
	});

	it('counts what was judged again once filter rows read again', () => {
		render(Exceptions, {
			exceptions: [
				{
					kind: 'filter_stand_ins_rejudged',
					severity: 'warning',
					since: 1,
					unit: 'torrents',
					value: 12,
					counts: { kept: 3, adult: 4, dropped: 1, hidden: 2 },
					fix: { kind: 'settings', target: 'filters' }
				}
			]
		});
		const row = screen.getByTestId('insights-exception-filter_stand_ins_rejudged');
		expect(row.textContent).toContain('12 released, 3 still held');
		expect(row.textContent).toContain('4 adult holds');
		expect(row.textContent).toContain('1 dropped, 2 hidden');
	});

	const coreGate = (core_gate: Record<string, number>, severity: 'warning' | 'error' = 'warning') =>
		render(Exceptions, {
			exceptions: [
				{
					kind: 'filter_core_gate',
					severity,
					since: 1,
					unit: null,
					value: null,
					core_gate: { phase: 1, after: 0, max_id: 400, ...core_gate },
					fix: { kind: 'settings', target: 'filters' }
				}
			]
		});

	it('says the core re-judge checks the likeliest torrents first in phase 1', () => {
		coreGate({ phase: 1 });
		const row = screen.getByTestId('insights-exception-filter_core_gate');
		expect(row.dataset.severity).toBe('warning');
		expect(row.textContent).toContain('the likeliest first');
		expect(row.textContent).toContain(
			"Until it's done, search and browse show only the torrents already checked. No action needed."
		);
		expect(row.textContent).not.toContain('%');
		expect(screen.queryByTestId('insights-exception-filter_core_gate-stuck')).toBeNull();
		expect(screen.getByTestId('insights-exception-filter_core_gate-fix').getAttribute('href')).toBe(
			'/settings/filters'
		);
	});

	it("shows phase 2's share as sent, and phase 1's words when there's none", () => {
		coreGate({ phase: 2, after: 117, progress: 0.29 });
		expect(text('insights-exception-filter_core_gate')).toContain(
			"checking every stored torrent again after a rules change: 29% done. Until it's done, search and browse show only the torrents already checked. No action needed."
		);
		cleanup();
		coreGate({ phase: 2, after: 399, progress: 0.99 });
		expect(text('insights-exception-filter_core_gate')).toContain(': 99% done');
		cleanup();
		coreGate({ phase: 2 });
		const row = text('insights-exception-filter_core_gate');
		expect(row).toContain('the likeliest first');
		expect(row).toContain('No action needed.');
		expect(row).not.toContain('%');
		expect(row).not.toContain('—');
	});

	it('says no "No action needed." for a re-judge stuck in phase 1 either', () => {
		coreGate({ phase: 1, stalled_since: 100, failed_attempts: 3 });
		const row = text('insights-exception-filter_core_gate');
		expect(row).toContain('the likeliest first');
		expect(row).not.toContain('No action needed.');
		expect(row).toContain('Copy diagnostics (Settings → About)');
	});

	it('joins "No action needed." with no space in zh', () => {
		setLocale('zh', { reload: false });
		try {
			coreGate({ phase: 1 });
			expect(text('insights-exception-filter_core_gate')).toContain('种子。无需操作。');
		} finally {
			setLocale('en', { reload: false });
		}
	});

	it('says how long the re-judge has been stuck and how many tries failed', () => {
		coreGate({ phase: 2, progress: 0.5, stalled_since: 100, failed_attempts: 1234 }, 'error');
		const row = screen.getByTestId('insights-exception-filter_core_gate');
		expect(row.dataset.severity).toBe('error');
		expect(row.textContent).toContain('Error:');
		expect(text('insights-exception-filter_core_gate-stuck')).toContain(
			'Stuck after 1,234 tries in a row. First failed try:'
		);
		expect(row.querySelector('[data-testid$="-stuck"] time')?.getAttribute('datetime')).toBe(
			new Date(100_000).toISOString()
		);
		expect(row.textContent).toContain('Copy diagnostics (Settings → About)');
		expect(row.textContent).not.toContain('No action needed.');
		expect(row.textContent).toContain('50% done.');
	});

	it('says so when nothing needs attention', () => {
		render(Exceptions, { exceptions: [] });
		expect(text('insights-exceptions-empty')).toBe('Nothing needs attention');
	});

	it('shows an unknown kind generically, and links nothing for a bad target', () => {
		render(Exceptions, {
			exceptions: [
				{
					kind: 'new_thing',
					severity: 'warning',
					since: 1,
					unit: null,
					value: null,
					fix: { kind: 'settings', target: '../etc' }
				}
			]
		});
		expect(text('insights-exception-new_thing')).toContain('Needs attention: new_thing');
		expect(screen.queryByTestId('insights-exception-new_thing-fix')).toBeNull();
	});
});

describe('imports (IMP-5)', () => {
	it('splits the total into crawled and imported', () => {
		vi.stubGlobal(
			'ResizeObserver',
			class {
				observe() {}
				unobserve() {}
				disconnect() {}
			}
		);
		render(Movement, { overview: o, query: q, rangeText: 'the last 7 days' });
		expect(text('insights-kpi-crawled')).toBe(formatCount(o.kpi.searchable_crawled));
		expect(text('insights-kpi-imported')).toBe(formatCount(o.kpi.imported));
	});
	it('shows "+ N imported" under New searchable only above zero, apart from the headline', () => {
		row({ kpi: { ...o.kpi, new_searchable_imported: 250_000 } });
		expect(text('insights-kpi-new-imported')).toBe('+ 250,000 imported');
		expect(text('insights-kpi-new-value')).toBe(formatCompact(o.kpi.new_searchable));
	});
	it('shows no imported line for zero', () => {
		row();
		expect(screen.queryByTestId('insights-kpi-new-imported')).toBeNull();
	});
	it("notes an import in the total's change only with a finished marker and a delta", () => {
		const kpi = { ...o.kpi, searchable_delta: 5 };
		const { unmount } = row({ kpi, annotations: IMPORT_ANNOTATIONS });
		expect(text('insights-kpi-delta-import')).toBe('Includes an import');
		unmount();
		row({ kpi, annotations: [IMPORT_ANNOTATIONS[0]!] });
		expect(screen.queryByTestId('insights-kpi-delta-import')).toBeNull();
	});
	it('words each marker with its counts', () => {
		expect(importText(IMPORT_ANNOTATIONS[0]!, 'en')).toBe('Import started');
		expect(importText(IMPORT_ANNOTATIONS[1]!, 'en')).toBe(
			'Import finished: 250,000 new, 1,234 already known'
		);
		expect(importText(IMPORT_ANNOTATIONS[2]!, 'en')).toBe('Import removed: 4,321 deleted');
	});
	it('makes restart and pause notes keyboard-reachable too', () => {
		vi.stubGlobal(
			'ResizeObserver',
			class {
				observe() {}
				disconnect() {}
				unobserve() {}
			}
		);
		render(Movement, { overview: o, query: q, rangeText: 'the last 7 days' });
		for (const kind of ['restart', 'paused']) {
			const li = screen.getByTestId(`insights-annotation-${kind}`);
			expect(li.getAttribute('tabindex')).toBe('0');
			expect(li.getAttribute('aria-label')).toContain(li.querySelector('span')!.textContent!);
		}
	});
	it('lists keyboard-reachable markers, and nothing without an import', () => {
		const { unmount } = render(ImportMarkers, { annotations: IMPORT_ANNOTATIONS, tz: 'UTC' });
		const li = screen.getByTestId('insights-import-marker-import_removed');
		expect(li.getAttribute('tabindex')).toBe('0');
		expect(li.getAttribute('aria-label')).toContain('Import removed: 4,321 deleted');
		unmount();
		render(ImportMarkers, { annotations: o.annotations, tz: 'UTC' });
		expect(screen.queryByTestId('insights-import-markers')).toBeNull();
	});
});
