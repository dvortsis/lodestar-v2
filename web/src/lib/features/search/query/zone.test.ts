import { afterEach, describe, expect, it, vi } from 'vitest';
import { setZone } from '$lib/i18n/locale.svelte';
import { searchTz } from './zone';

/** The browser's `getTimezoneOffset()`: minutes WEST of UTC, the opposite sign of the API's `tz`. */
const offset = (minutesWest: number) =>
	vi.spyOn(Date.prototype, 'getTimezoneOffset').mockReturnValue(minutesWest);

afterEach(() => {
	vi.restoreAllMocks();
	vi.useRealTimers();
	setZone('');
});

describe('searchTz with the display time zone on Automatic (the browser’s)', () => {
	it.each([
		['east of UTC (UTC+1)', -60, 60],
		['west of UTC (UTC-5)', 300, -300],
		['a part-hour zone (UTC+5:45)', -345, 345],
		['the widest east (UTC+14)', -840, 840],
		['the widest west the API takes', 840, -840]
	])('sends the offset in minutes east of UTC, %s', (_, west, east) => {
		offset(west);
		expect(searchTz()).toBe(east);
	});

	it('sends 0 at UTC, never -0 or null', () => {
		offset(0);
		expect(Object.is(searchTz(), 0)).toBe(true);
	});

	it('reads the offset on every call, so a daylight-saving change applies to the next request', () => {
		const spy = offset(-60);
		expect(searchTz()).toBe(60);
		spy.mockReturnValue(-120);
		expect(searchTz()).toBe(120);
	});

	it.each([
		['past the API’s range', -841],
		['not a whole minute', -60.5],
		['not a number', Number.NaN]
	])('falls back to null (the server’s UTC) for an offset %s', (_, west) => {
		offset(west);
		expect(searchTz()).toBeNull();
	});
});

describe('searchTz with a display time zone saved in Settings', () => {
	/** A fixed instant, so a zone's daylight-saving offset is known. */
	const at = (iso: string) => {
		vi.useFakeTimers({ toFake: ['Date'] });
		vi.setSystemTime(new Date(iso));
	};

	it('sends the saved zone’s offset, not the browser’s', () => {
		offset(0);
		at('2026-07-01T12:00:00Z');
		setZone('Asia/Kathmandu');
		expect(searchTz()).toBe(345);
	});

	it.each([
		['in winter', '2026-01-15T12:00:00Z', -300],
		['in summer (daylight saving)', '2026-07-15T12:00:00Z', -240]
	])('follows the saved zone’s daylight saving, %s', (_, iso, east) => {
		// No offset mocked: on a machine in that zone the browser's own offset is the same.
		at(iso);
		setZone('America/New_York');
		expect(searchTz()).toBe(east);
	});

	it('sends a saved part-hour zone west of UTC', () => {
		at('2026-01-15T12:00:00Z');
		setZone('America/St_Johns');
		expect(searchTz()).toBe(-210);
	});

	it('sends 0 for a saved zone at UTC', () => {
		at('2026-07-01T12:00:00Z');
		setZone('Etc/UTC');
		expect(Object.is(searchTz(), 0)).toBe(true);
	});

	it('uses the browser’s offset for a zone this browser doesn’t know, as the dates shown do', () => {
		offset(-120);
		setZone('Mars/Olympus_Mons');
		expect(searchTz()).toBe(120);
	});
});
