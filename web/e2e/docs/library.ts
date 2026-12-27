// Made-up torrents and their facets for the pictures (the guide's, and the new design's in e2e/look).
import type { components } from '../../src/lib/api/schema';
import { detail, siblings } from '../detail.fixtures';
import { body, hits, server } from '../search-results.fixtures';

export type Facets = components['schemas']['FacetsResponse'];
export type Term = components['schemas']['TermFacet'];
export const GiB = 2 ** 30;
export const DAY = 86_400;
// Matches the frozen clock in `freeze` (2026-01-15 12:00 UTC).
export const NOW = 1_768_478_400;

export const term = (values: [string, number][], selected?: string): Term => ({
	approx: false,
	distinct: values.length,
	other: 0,
	partial: false,
	stopped: false,
	values: values.map(([value, count]) => ({
		value,
		count,
		selected: value === selected,
		excluded: false
	}))
});

export const facets = (): Facets => ({
	backfill_before: NOW - 20 * DAY,
	buckets: { seeders: null, trackers: null },
	canonical: '',
	facets: {
		type: term([
			['movie', 412],
			['tv', 228]
		]),
		res: term(
			[
				['1080p', 640],
				['2160p', 210],
				['480p', 33]
			],
			'1080p'
		),
		ext: term([
			['mkv', 498],
			['mp4', 142]
		]),
		lang: term([['en', 590]])
	},
	histograms: {
		size: {
			approx: false,
			missing: 0,
			unit: 'bytes',
			bins: [
				{ lo: 0, hi: GiB, count: 160, backfill: false },
				{ lo: GiB, hi: 4 * GiB, count: 330, backfill: false },
				{ lo: 4 * GiB, hi: 16 * GiB, count: 104, backfill: false },
				{ lo: 16 * GiB, hi: null, count: 46, backfill: false }
			]
		},
		discovered: {
			approx: false,
			missing: 0,
			unit: 'week',
			bins: [
				{ lo: NOW - 28 * DAY, hi: NOW - 21 * DAY, count: 250, backfill: true },
				{ lo: NOW - 21 * DAY, hi: NOW - 14 * DAY, count: 200, backfill: false },
				{ lo: NOW - 14 * DAY, hi: NOW - 7 * DAY, count: 100, backfill: false },
				{ lo: NOW - 7 * DAY, hi: NOW, count: 90, backfill: false }
			]
		}
	},
	sample_rate: null,
	sampled: false,
	source_names: {},
	stopped: false,
	took_ms: 1,
	total: 640,
	total_approx: false,
	unavailable: ['seeders', 'trackers']
});

/** Made-up torrents for Search and its drawer: what they hold varies as real ones do. */
const TITLES = [
	['Lantern Keeper S01', 'Lantern.Keeper.S01.1080p.WEB-DL.x265', 'tv', 9, 142, 14.2, 2],
	['The Paper Lantern', 'The.Paper.Lantern.2023.1080p.BluRay.x264', 'movie', 3, 88, 8.7, 3],
	['Lantern Bay S02E04', 'Lantern.Bay.S02E04.1080p.WEB.h264', 'tv', 1, 61, 1.9, 5],
	['Harbour Lantern', 'Harbour.Lantern.2019.1080p.WEB-DL', 'movie', 4, 54, 5.3, 8],
	['Lantern Street S03', 'Lantern.Street.S03.COMPLETE.1080p', 'tv', 11, 47, 18.6, 13],
	['A Lantern in the Fog', 'A.Lantern.in.the.Fog.2021.1080p.x265', 'movie', 2, 33, 3.1, 21],
	['The Lantern Makers', 'The.Lantern.Makers.2024.1080p.WEB', 'movie', 3, 29, 4.4, 24],
	['Lantern Keeper S02E01', 'Lantern.Keeper.S02E01.1080p.WEB-DL', 'tv', 2, 26, 2.2, 27],
	['Midnight Lantern', 'Midnight.Lantern.2018.1080p.BluRay', 'movie', 5, 18, 9.6, 30],
	['Lantern Hill', 'Lantern.Hill.2020.1080p.WEB.x264', 'movie', 3, 12, 6.8, 34],
	['The Glass Lantern', 'The.Glass.Lantern.2017.1080p.WEB-DL', 'movie', 2, 11, 3.7, 41],
	['Lantern Bay S01', 'Lantern.Bay.S01.1080p.BluRay.x265', 'tv', 10, 9, 21.4, 45],
	['Two Lanterns', 'Two.Lanterns.2022.1080p.WEB.h264', 'movie', 3, 8, 5.9, 52],
	['Lantern Street S02E07', 'Lantern.Street.S02E07.1080p.WEB', 'tv', 1, 6, 1.6, 58],
	['The Lantern Road', 'The.Lantern.Road.2016.1080p.BluRay', 'movie', 4, 5, 8.1, 63]
] as const;
const SHARES = [96, 99, 100, 94, 97, 99, 92, 100, 95, 98, 99, 97, 96, 100, 93];

export const library = (n: number, from = 0) =>
	hits(n, from).map((h, i) => {
		const [title, name, type, files, seeders, gib, days] = TITLES[(from + i) % TITLES.length]!;
		const [size, video] = [Math.round(gib * GiB), SHARES[(from + i) % SHARES.length]!];
		const at = NOW - days * DAY;
		return {
			...h,
			title,
			name,
			content_type: type,
			files,
			seeders,
			size,
			flags: [],
			discovered_at: at,
			metadata_at: at + 60,
			last_seen_at: NOW - DAY,
			last_scrape_at: NOW - 3600,
			composition: [
				{ group: 'video', files: files > 8 ? files - 1 : 1, pct_bytes: video },
				...(video < 100
					? [{ group: 'audio', files: files > 8 ? 1 : files - 1, pct_bytes: 100 - video }]
					: [])
			].map((c) => ({
				...c,
				bytes: Math.round((size * c.pct_bytes) / 100),
				pct_files: Math.round((100 * c.files) / files)
			}))
		} as typeof h;
	});

export function serveSearch(mock: Parameters<typeof server>[0]) {
	server(mock, () => body(library(50), { total: 640, next_cursor: 'next' }));
	mock.on('facetsPost', () => facets());
	const [first] = library(1);
	const folder = 'Lantern.Keeper.S01.1080p.WEB-DL.x265';
	const files = [
		...Array.from({ length: 8 }, (_, i) => ({
			path: `${folder}/Lantern.Keeper.S01E0${i + 1}.mkv`,
			size: Math.round((first!.size * 0.96) / 8),
			attrs: []
		})),
		{ path: `${folder}/Extras/Soundtrack.flac`, size: Math.round(first!.size * 0.04), attrs: [] }
	];
	// What Lodestar read from the name, which gives no year.
	const related = siblings(first!.hash);
	mock.on('getTorrentSiblings', {
		...related,
		identity: { ...related.identity, title_words: ['lantern', 'keeper'], years: [] }
	});
	mock.on('getTorrent', {
		...detail(),
		...Object.fromEntries(
			(
				[
					'hash',
					'name',
					'files',
					'size',
					'seeders',
					'flags',
					'composition',
					'discovered_at',
					'metadata_at'
				] as const
			).map((k) => [k, first![k]])
		),
		last_seen_at: first!.last_seen_at,
		last_scrape_at: first!.last_scrape_at,
		magnet: `magnet:?xt=urn:btih:${first!.hash}`,
		file_list: files,
		file_list_total: files.length
	});
}
