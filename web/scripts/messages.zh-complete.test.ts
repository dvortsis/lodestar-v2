// Every en message has a zh message with the same placeholders, in the real catalogues.
// The generator only warns about a missing zh key, so this test is what keeps the gap from
// coming back silently (H-zh: the zh catalogue was 473 keys short).
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { discover, merge, placeholders } from './messages.ts';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const result = merge(discover(root));

const names = (text: string) =>
	[...new Set((placeholders(text) as { names: string[] }).names)].sort().join(',');

/** What a zh message may say in Latin letters alone: names, units and abbreviations. */
const NAMES = new Set(
	(
		'API BitTorrent Compose DHT Discord Docker GiB HDR KiB Lodestar MB MiB RSS Rust SHA STARTTLS TLS ' +
		'Torznab Tracker UTC Unraid VPN VR Webhook Windows ntfy systemd v2'
	).split(' ')
);
/** Messages that are a sample, not words. */
const SAMPLES = new Set(['appearance_card_result']);
const words = (text: string) => text.replace(/\{[^}]*\}/g, ' ').match(/\p{L}[\p{L}\d]*/gu) ?? [];

describe('zh message catalogue', () => {
	it('has no catalogue errors', () => {
		expect(result.errors).toEqual([]);
	});

	it('has a zh message for every en key', () => {
		const missing = Object.keys(result.messages.en).filter((k) => !(k in result.messages.zh));
		expect(missing).toEqual([]);
	});

	it('uses the same placeholders in zh as in en', () => {
		const mismatched = Object.keys(result.messages.zh).filter(
			(k) => names(result.messages.en[k] ?? '') !== names(result.messages.zh[k] ?? '')
		);
		expect(mismatched).toEqual([]);
	});

	it('leaves no message in English, apart from names and units', () => {
		const english = Object.entries(result.messages.zh)
			.filter(([key, text]) => !SAMPLES.has(key) && !/\p{Script=Han}/u.test(text))
			.filter(([, text]) => words(text).some((w) => !NAMES.has(w)));
		expect(english, 'translate these, or add a name to NAMES').toEqual([]);
	});

	it('uses the glossary’s name for each thing (docs/ui-glossary.md §2)', () => {
		const retired = /对等[端点]|抓取器|伴侣应用|伴随程序|警报|屏蔽列表|对比(?!度)|(抓取|爬虫)强度/;
		const old = Object.entries(result.messages.zh).filter(([, text]) => retired.test(text));
		expect(old).toEqual([]);
	});

	it('covers every en key (coverage 1)', () => {
		expect(result.coverage.zh).toBe(1);
	});
});
