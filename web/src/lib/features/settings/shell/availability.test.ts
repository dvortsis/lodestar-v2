import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/svelte';
import { createRawSnippet } from 'svelte';
import type { components } from '$lib/api/schema';
import { checkAvailable, forgetAvailable, hiddenBy } from './availability';
import { isHidden } from './screens';
import { search, type FindEntry } from './find';
import SettingsShell from './SettingsShell.svelte';

type Connection = components['schemas']['SystemInfo']['connections'][number];

const get = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { get }
}));
const page = vi.hoisted(() => ({ url: new URL('http://x/settings'), params: {} }));
vi.mock('$app/state', () => ({ page }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(() => Promise.resolve()) }));
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));

const row = (state: 'on' | 'off', count: number | null): Connection => ({
	count,
	kind: 'companions',
	last_checked_at: null,
	settings: 'companions',
	state
});
const system = (...connections: Connection[]) => ({ connections });
const until = (check: () => void) => waitFor(check, { timeout: 10_000 });

afterEach(() => {
	forgetAvailable();
	get.mockReset();
});

describe('which screens /system hides', () => {
	it('hides Companions when they are off for this run (off, no count)', () => {
		expect(hiddenBy(system(row('off', null)))).toEqual(['companions']);
	});

	it('hides Workers the same way, and both together', () => {
		const workers = { ...row('off', null), kind: 'workers' as const, settings: 'workers' };
		expect(hiddenBy(system(workers))).toEqual(['workers']);
		expect(hiddenBy(system(workers, row('off', null)))).toEqual(['companions', 'workers']);
	});

	it('keeps Workers when the server says nothing of them', () => {
		const workers = { ...row('off', null), kind: 'workers' as const, state: null };
		expect(hiddenBy(system(workers))).toEqual([]);
	});

	it('keeps Companions when they are on with none installed, on, or not said', () => {
		expect(hiddenBy(system(row('off', 0)))).toEqual([]);
		expect(hiddenBy(system(row('on', 2)))).toEqual([]);
		expect(hiddenBy(system())).toEqual([]);
		expect(hiddenBy({})).toEqual([]);
	});
});

describe('reading /system', () => {
	it('asks once, and hides what it says', async () => {
		get.mockResolvedValue(system(row('off', null)));
		checkAvailable();
		checkAvailable();
		await until(() => expect(isHidden('companions')).toBe(true));
		expect(get).toHaveBeenCalledTimes(1);
		expect(get).toHaveBeenCalledWith('/system');
	});

	it('keeps every screen on a failure, and asks again next time', async () => {
		get.mockRejectedValueOnce(new Error('offline'));
		checkAvailable();
		await until(() => expect(get).toHaveBeenCalledTimes(1));
		await Promise.resolve();
		expect(isHidden('companions')).toBe(false);
		get.mockResolvedValue(system(row('off', null)));
		checkAvailable();
		await until(() => expect(isHidden('companions')).toBe(true));
		expect(get).toHaveBeenCalledTimes(2);
	});
});

describe('the navigation and find', () => {
	const children = createRawSnippet(() => ({ render: () => '<p>Body</p>' }));
	const nav = () => screen.getByRole('navigation');

	it('lists Companions until /system says they are off, then leaves them out', async () => {
		let answer: (v: unknown) => void = () => {};
		get.mockReturnValue(new Promise((r) => (answer = r)));
		render(SettingsShell, { children });
		await until(() => expect(nav().textContent).toContain('Companions'));
		answer(system(row('off', null)));
		await until(() => expect(nav().textContent).not.toContain('Companions'));
		expect(nav().textContent).toContain('Crawler');
	});

	it('keeps Companions when /system fails', async () => {
		get.mockRejectedValue(new Error('offline'));
		render(SettingsShell, { children });
		await until(() => expect(get).toHaveBeenCalled());
		await Promise.resolve();
		expect(nav().textContent).toContain('Companions');
	});

	it('find leaves out a hidden screen and its fields', async () => {
		const entry = (screenId: string, label: string): FindEntry => ({
			screen: screenId,
			screenTitle: label,
			label,
			trail: label,
			href: `/settings/${screenId}`,
			hay: label.toLowerCase(),
			head: label.toLowerCase()
		});
		const all = [entry('companions', 'Companions'), entry('crawler', 'Companion port')];
		expect(search(all, 'compan').map((e) => e.screen)).toEqual(['companions', 'crawler']);
		get.mockResolvedValue(system(row('off', null)));
		checkAvailable();
		await until(() => expect(isHidden('companions')).toBe(true));
		expect(search(all, 'compan').map((e) => e.screen)).toEqual(['crawler']);
	});
});
