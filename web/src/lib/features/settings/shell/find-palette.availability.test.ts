// The command palette's "Settings: …" rows leave out a screen that can't act in this run, even
// when Settings hasn't been open in this page load (X-dra-companions-nav).
import { afterEach, expect, it, vi } from 'vitest';
import { forgetAvailable } from './availability';
import type { FindEntry } from './find';
import { settingsRows } from './find-palette';

const get = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { get }
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));

const entry = (screen: string, label: string): FindEntry => ({
	screen,
	screenTitle: label,
	label,
	trail: label,
	href: `/settings/${screen}`,
	hay: label.toLowerCase(),
	head: label.toLowerCase()
});
vi.mock('./find', async (original) => ({
	...(await original<typeof import('./find')>()),
	loadFindIndex: () =>
		Promise.resolve([entry('companions', 'Companions'), entry('crawler', 'Companion port')])
}));

const companions = (count: number | null) => ({
	connections: [
		{ count, kind: 'companions', last_checked_at: null, settings: 'companions', state: 'off' }
	]
});

afterEach(() => {
	forgetAvailable();
	get.mockReset();
});

it('leaves Companions out when /system says they are off for this run', async () => {
	get.mockResolvedValue(companions(null));
	const rows = await settingsRows('compan');
	expect(get).toHaveBeenCalledWith('/system');
	expect(rows.map((r) => r.id)).toEqual(['settings:/settings/crawler']);
});

it('keeps Companions when they are on, and when /system fails', async () => {
	get.mockResolvedValue(companions(0));
	expect((await settingsRows('compan')).map((r) => r.id)).toContain(
		'settings:/settings/companions'
	);
	forgetAvailable();
	get.mockRejectedValue(new Error('offline'));
	expect((await settingsRows('compan')).map((r) => r.id)).toContain(
		'settings:/settings/companions'
	);
});
