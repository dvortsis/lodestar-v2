// The active-filter strip's model (§10.4): one chip per structured top-level clause of the server's
// AST. Free text stays in the bar. Labels come from messages, with values through $lib/format only;
// the client never reads or prints query text itself (a removal goes back through the server).
import {
	formatBytes,
	formatCount,
	formatDate,
	formatScore,
	formatShare,
	formatSpan
} from '$lib/format';
import { ID_LABELS } from '$lib/format/label-id';
import { currentLocale } from '$lib/i18n/locale.svelte';
import { m } from '$lib/paraglide/messages.js';
import type { Ast } from '$lib/state/search.svelte';
import { groupText } from './group-labels.svelte';

/** A label piece: plain text, or a value shown in mono (`full` is read instead of `mono`). */
export type Part = string | { mono: string; full?: string };

export interface Label {
	parts: Part[];
	/** The whole label as plain text: the accessible name and the announcement. */
	text: string;
}

export interface Clause {
	node: Ast;
	/** Position among the top-level clauses. */
	index: number;
	label: Label;
}

type Of<O extends Ast['op']> = Extract<Ast, { op: O }>;

/** Nested labels stop here, and a label longer than this is cut. */
const MAX_DEPTH = 3;
const MAX_CHARS = 80;
const ELLIPSIS = '…';
/** Hashes show this many characters; the accessible name keeps all 40. */
const HASH_CHARS = 12;

/** The top-level clauses: the `of` of a root `and`, else the root alone; `all` has none. */
export function topLevel(ast: Ast | null | undefined): Ast[] {
	if (!ast || ast.op === 'all') return [];
	return ast.op === 'and' ? ast.of : [ast];
}

/** Free text (any field): stays in the bar, gets no chip. */
export function isFreeText(node: Ast): boolean {
	switch (node.op) {
		case 'word':
		case 'phrase':
		case 'near':
		case 'prefix':
		case 'fuzzy':
			return node.field === 'any';
		case 'or':
			return node.of.every(isFreeText);
		default:
			return false;
	}
}

/** The clauses that get a chip, in query order. */
export function chipClauses(ast: Ast | null | undefined): Clause[] {
	return topLevel(ast).flatMap((node, index) =>
		isFreeText(node) ? [] : [{ node, index, label: label(node) }]
	);
}

function rebuild(of: Ast[]): Ast {
	const [only] = of;
	if (!only) return { op: 'all' };
	return of.length === 1 ? only : { op: 'and', of };
}

/** The root with top-level clause `index` removed: one left is unwrapped, none is `all`. */
export function rootWithout(ast: Ast, index: number): Ast {
	return rebuild(topLevel(ast).filter((_, i) => i !== index));
}

/** "Clear all": keeps the free text, drops every structured clause. */
export function withoutFilters(ast: Ast | null | undefined): Ast {
	return rebuild(topLevel(ast).filter(isFreeText));
}

// ---- labels ----------------------------------------------------------------------------------

const SLOT = '\u0001';

/** A message whose placeholders hold label parts: fills them in, keeping mono parts as parts. */
function compose<P extends object>(message: (p: P) => string, params: Record<keyof P, Part[]>) {
	const slots: Part[][] = [];
	const marked: Record<string, string> = {};
	for (const [key, parts] of Object.entries(params) as [string, Part[]][]) {
		marked[key] = `${SLOT}${slots.length}${SLOT}`;
		slots.push(parts);
	}
	return message(marked as P)
		.split(SLOT)
		.flatMap((piece, i) => (i % 2 ? (slots[Number(piece)] ?? []) : piece ? [piece] : []));
}

const plain = (parts: Part[]) =>
	parts.map((p) => (typeof p === 'string' ? p : (p.full ?? p.mono))).join('');

const mono = (text: string): Part => ({ mono: text });

/** Values joined as a short list ("Movie, TV"), in the current locale. */
function list(items: Part[][], type: 'unit' | 'disjunction' | 'conjunction' = 'unit'): Part[] {
	if (items.length === 1) return items[0] ?? [];
	// "Movie, TV" for values; "a and b" / "a or b" for clauses (short would print "&").
	const style = type === 'unit' ? 'short' : 'long';
	const fmt = new Intl.ListFormat(currentLocale(), { type, style });
	const out: Part[] = [];
	let next = 0;
	// Elements come back in order; literals are the locale's separators ("," "or").
	for (const piece of fmt.formatToParts(items.map((_, i) => String(i)))) {
		out.push(...(piece.type === 'element' ? (items[next++] ?? []) : [piece.value]));
	}
	return out;
}

const pair = (key: string, value: Part[]) => compose(m.search_filters_pair, { key: [key], value });

const NUM_KEY: Record<Of<'range'>['field'], () => string> = {
	size: m.search_filters_size,
	files: m.search_filters_files,
	largest: m.search_filters_largest,
	piece: m.search_filters_piece,
	year: m.search_filters_year,
	season: m.search_filters_season,
	episode: m.search_filters_episode,
	junk: m.search_filters_junk_score,
	seeders: m.seeders,
	leechers: m.leechers,
	trackers: m.trackers_reporting,
	dht: m.dht_estimate
};

// Unit, bytes, and the digits of a fraction of one.
const DECIMAL: [string, number, number][] = [
	['TB', 1e12, 12],
	['GB', 1e9, 9],
	['MB', 1e6, 6],
	['KB', 1e3, 3]
];
const IEC = [1024 ** 4, 1024 ** 3, 1024 ** 2, 1024];

/** Significant digits of a whole number, trailing zeros dropped. */
function significant(n: number): number {
	let s = String(n);
	while (s.length > 1 && s.endsWith('0')) s = s.slice(0, -1);
	return s.length;
}

/**
 * A size in the decimal unit the user typed (`10 GB`, `1.5 GB`, `700 MB`), or null when an IEC
 * unit or plain bytes writes it with as few significant digits. The same rule as the server's
 * typed echo (crates/search query.rs `typed_bytes_text`), on the exact byte value.
 */
function decimalEcho(n: number): string | null {
	if (!Number.isSafeInteger(n) || n < 1000 || n % 1000 !== 0) return null;
	const iec = IEC.find((u) => n % u === 0);
	if (iec !== undefined && significant(n / iec) <= significant(n)) return null;
	const [unit, mult, width] = DECIMAL.find(([, m]) => n >= m)!;
	const frac = String(n % mult)
		.padStart(width, '0')
		.replace(/0+$/, '');
	return `${Math.floor(n / mult)}${frac ? `.${frac}` : ''}\u00a0${unit}`;
}

/**
 * `size:` and `largest:` echo the unit the user typed (§10.12, U12): `10GB` shows "10 GB", not
 * formatBytes' "9.31 GiB". It's the user's text, not a measured size, so it skips formatBytes (and
 * keeps the query's `.` decimal point). A bound one byte short of (or past) a round size, as `<10GB`
 * and `>10GB` give, echoes that size, as formatBytes rounds `<16GiB` to 16 GiB. Anything else is
 * formatBytes, as before.
 */
function typedSize(n: number, locale: string): string {
	const near = [n, n + 1, n - 1].map((v) => (v >= 1e6 || v === n ? decimalEcho(v) : null));
	return near.find((e) => e !== null) ?? formatBytes(n, locale);
}

/** Byte fields go through formatBytes (size and largest echo a typed decimal unit); counts and
 *  scores through theirs; year, season and episode are identifiers, shown as plain integers (no
 *  grouping: "2019", not "2,019"). */
function numValue(field: Of<'range'>['field'], n: number): string {
	const locale = currentLocale();
	switch (field) {
		case 'size':
		case 'largest':
			return typedSize(n, locale);
		case 'piece':
			return formatBytes(n, locale);
		case 'files':
		case 'seeders':
		case 'leechers':
		case 'trackers':
		case 'dht':
			return formatCount(n, locale);
		case 'junk':
			return formatScore(n, locale);
		default:
			return String(n);
	}
}

function bounds(
	key: string,
	lo: number | null,
	hi: number | null,
	show: (n: number) => string
): Part[] {
	if (lo !== null && hi !== null) {
		return lo === hi
			? pair(key, [show(lo)])
			: compose(m.search_filters_between, { key: [key], lo: [show(lo)], hi: [show(hi)] });
	}
	if (lo !== null) return compose(m.search_filters_at_least, { key: [key], value: [show(lo)] });
	if (hi !== null) return compose(m.search_filters_at_most, { key: [key], value: [show(hi)] });
	return compose(m.search_filters_any_value, { key: [key] });
}

type When = NonNullable<Of<'date'>['from']>;

/** Query dates are UTC days (docs/query-language.md "Dates"). */
const day = (at: number) => formatDate(at, currentLocale(), { timeZone: 'UTC' });
const span = (ago: number) => formatSpan(ago, currentLocale());
const end = (w: When) => ('ago' in w ? m.search_filters_ago({ span: span(w.ago) }) : day(w.at));

const DATE_KEY: Record<Of<'date'>['field'], () => string> = {
	discovered: m.discovered,
	seen: m.last_seen
};

function dateLabel(node: Of<'date'>): Part[] {
	const key = DATE_KEY[node.field]();
	const { from, to } = node;
	if (from && !to) {
		return 'ago' in from
			? [m.search_filters_in_last({ key, span: span(from.ago) })]
			: [m.search_filters_since({ key, date: day(from.at) })];
	}
	if (to && !from) {
		return 'ago' in to
			? [m.search_filters_more_than_ago({ key, span: span(to.ago) })]
			: [m.search_filters_until({ key, date: day(to.at) })];
	}
	if (from && to) {
		// One UTC day, as `discovered:2026-01-01` gives.
		if ('at' in from && 'at' in to && to.at - from.at === 86_399 && from.at % 86_400 === 0)
			return [m.search_filters_on({ key, date: day(from.at) })];
		return [m.search_filters_date_between({ key, from: end(from), to: end(to) })];
	}
	return compose(m.search_filters_any_value, { key: [key] });
}

/** Minutes after midnight as a 24-hour clock time ("22:00"), as the query writes it. */
const clock = (minutes: number) =>
	`${String(Math.floor(minutes / 60)).padStart(2, '0')}:${String(minutes % 60).padStart(2, '0')}`;

const TEXT_KEY: Record<Of<'word'>['field'], (() => string) | undefined> = {
	any: undefined,
	name: m.raw_name,
	title: m.resolved_title,
	path: m.search_filters_path
};

/** Free-text syntax for a text clause, as the user would type it (the value only). */
function textValue(node: Of<'word' | 'phrase' | 'near' | 'prefix' | 'fuzzy'>): string {
	switch (node.op) {
		case 'word':
			return node.word;
		case 'phrase':
			return `"${node.text}"`;
		case 'near':
			return node.words.join(` NEAR/${node.slop} `);
		case 'prefix':
			return `${node.prefix}*`;
		case 'fuzzy':
			return `~${node.word}`;
	}
}

const FLAG_KEY: Record<string, () => string> = {
	private: m.search_filters_flag_private,
	v2: m.search_filters_flag_v2,
	hybrid: m.search_filters_flag_hybrid,
	imported: m.search_filters_flag_imported,
	backfill: m.backfill,
	files_partial: m.search_filters_flag_partial,
	ambiguous: m.search_filters_flag_ambiguous,
	hidden: m.hidden_by_filters,
	demoted: m.search_filters_flag_demoted,
	flagged: m.search_filters_flag_flagged
};

const TAG_KEY: Record<Of<'tag'>['key'], () => string> = {
	type: m.content_type,
	res: m.search_filters_res,
	hdr: m.search_filters_hdr,
	codec: m.search_filters_codec,
	audio: m.search_filters_audio,
	lang: m.search_filters_lang,
	group: m.search_filters_group,
	has: m.search_filters_has,
	resolved: m.search_filters_resolved,
	adult: m.adult_kind,
	...ID_LABELS
};

// The glossary's `content_type` and `adult_kind` lists: labelled values, not codes.
const TYPE_VALUE: Record<string, () => string> = {
	movie: m.search_filters_type_movie,
	tv: m.search_filters_type_tv,
	music: m.search_filters_type_music,
	audiobook: m.search_filters_type_audiobook,
	ebook: m.search_filters_type_ebook,
	comic: m.search_filters_type_comic,
	software: m.search_filters_type_software,
	game: m.search_filters_type_game,
	images: m.search_filters_type_images,
	video: m.search_filters_type_video,
	other: m.search_filters_type_other,
	adult: m.search_filters_type_adult
};

/** `adult:` subtypes by name (the facet rail names them the same way). */
export const ADULT_VALUE: Record<string, () => string> = {
	scene: m.search_filters_adult_scene,
	movie: m.search_filters_adult_movie,
	photos: m.search_filters_adult_photos,
	comics: m.search_filters_adult_comics,
	game: m.search_filters_adult_game,
	vr: m.search_filters_adult_vr,
	audio: m.search_filters_adult_audio
};

/** `cat:` and `bytes:` kinds are the glossary's file categories. */
const CATEGORY: Record<string, () => string> = {
	video: m.video,
	audio: m.audio,
	image: m.image,
	document: m.document,
	ebook: m.ebook,
	archive: m.archive,
	disc: m.disc,
	software: m.software,
	subtitle: m.subtitle,
	other: m.other
};

function tagValue(key: Of<'tag'>['key'], value: string): Part[] {
	const named = key === 'type' ? TYPE_VALUE[value] : key === 'adult' ? ADULT_VALUE[value] : null;
	// A release group as the rail names it, when the client holds that label (X-group-chip-label).
	return [named ? named() : mono(key === 'group' ? groupText(value) : value)];
}

function shareLabel(node: Of<'share'>): Part[] {
	const name = CATEGORY[node.cat]?.() ?? node.cat;
	const key = (node.by === 'count' ? m.search_filters_share_files : m.search_filters_share_bytes)({
		cat: name
	});
	const pct = (n: number) => formatShare(n, currentLocale());
	// Shares run 0–100: an open end is 0 or 100 (the server prints `cat:video>=80` the same way).
	const { lo, hi } = node;
	// A bare `cat:video` is 1–100% of the files: it reads as "has some", not as a percentage.
	if (node.by === 'count' && lo === 1 && hi === 100)
		return [m.search_filters_share_some({ cat: name })];
	if (lo === hi) return bounds(key, lo, hi, pct);
	return bounds(key, lo > 0 ? lo : null, hi < 100 ? hi : null, pct);
}

/** A pattern as the query bar has it: `/` and `"` are escaped there, and nothing else is. */
const asTyped = (pattern: string) =>
	`/${pattern.replace(/\\[^]|[/"]/g, (c) => (c.length > 1 ? c : `\\${c}`))}/`;

/** Label parts for any node; nested clauses are labelled recursively up to MAX_DEPTH. */
function parts(node: Ast, depth: number): Part[] {
	if (depth > MAX_DEPTH) return [ELLIPSIS];
	const inner = (n: Ast) => parts(n, depth + 1);
	switch (node.op) {
		case 'all':
			return [m.search_filters_everything()];
		case 'and':
			return compose(m.search_filters_all_of, {
				clauses: list(node.of.map(inner), 'conjunction')
			});
		case 'or':
			return compose(m.search_filters_any_of, {
				clauses: list(node.of.map(inner), 'disjunction')
			});
		case 'not':
			return compose(m.search_filters_not, { clause: inner(node.of) });
		case 'file':
			return compose(m.search_filters_file, { clause: inner(node.of) });
		case 'word':
		case 'phrase':
		case 'near':
		case 'prefix':
		case 'fuzzy': {
			const key = TEXT_KEY[node.field];
			const value = [mono(textValue(node))];
			return key ? pair(key(), value) : value;
		}
		case 'regex':
			return pair(m.search_filters_pattern(), [mono(asTyped(node.pattern))]);
		case 'range':
			return bounds(NUM_KEY[node.field](), node.lo, node.hi, (n) => numValue(node.field, n));
		case 'date':
			return dateLabel(node);
		case 'ext':
			return pair(
				m.search_filters_ext(),
				list(node.any.map((e) => [mono(`.${e.replace(/^\./, '')}`)]))
			);
		case 'flag':
			return pair(FLAG_KEY[node.name]?.() ?? node.name, [
				node.value ? m.search_filters_yes() : m.search_filters_no()
			]);
		case 'hash': {
			const short =
				node.hash.length > HASH_CHARS ? node.hash.slice(0, HASH_CHARS) + ELLIPSIS : node.hash;
			return pair(m.search_filters_hash(), [{ mono: short, full: node.hash }]);
		}
		case 'tag':
			return pair(TAG_KEY[node.key](), list(node.any.map((v) => tagValue(node.key, v))));
		case 'share':
			return shareLabel(node);
		case 'time_of_day':
			// The app sends no time zone yet, so the server reads these as UTC (query-language.md).
			return [
				m.search_filters_time({ key: m.discovered(), from: clock(node.from), to: clock(node.to) })
			];
		case 'verified':
		case 'source':
		case 'network':
			// Provenance (SRC-3) shows as its query text until SRC-17 gives it words.
			return [mono(`${node.op}:${node.any.join(',')}`)];
		case 'sig':
			// A payload signature (GS-0) shows as its query text until the UI gives it words.
			return [mono(`sig:${node.sig}`)];
		default: {
			// Exhaustive: a new AST op fails type-checking here until it has a label.
			const unknown: never = node;
			void unknown;
			return [m.search_filters_unknown()];
		}
	}
}

/** Cuts the visible parts to MAX_CHARS; `text` keeps the whole label (and the full hash). */
function truncate(all: Part[]): Part[] {
	let left = MAX_CHARS;
	const out: Part[] = [];
	for (const p of all) {
		const shown = typeof p === 'string' ? p : p.mono;
		if (shown.length <= left) {
			out.push(p);
			left -= shown.length;
			continue;
		}
		let at = Math.max(0, left);
		// Never between the halves of a surrogate pair (an emoji in a tag value).
		if (at > 0 && /[\uD800-\uDBFF]/.test(shown.charAt(at - 1))) at--;
		const cut = shown.slice(0, at) + ELLIPSIS;
		out.push(typeof p === 'string' ? cut : { mono: cut, full: p.full ?? p.mono });
		break;
	}
	return out;
}

export function label(node: Ast): Label {
	const all = parts(node, 0);
	return { parts: truncate(all), text: plain(all) };
}
