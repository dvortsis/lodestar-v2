import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/svelte';
import StatusPill from './StatusPill.svelte';
import type { PillState } from './status';

const pill = (state: PillState) => render(StatusPill, { state });
const none = { searchable: null, done: null, total: null };

describe('StatusPill', () => {
	it('is a link to Insights with an accessible name that keeps the words', () => {
		pill({ kind: 'crawling', ...none, searchable: 1_234_567 });
		const link = screen.getByTestId('status-pill');
		expect(link.getAttribute('href')).toBe('/insights');
		expect(link.textContent).toContain('Working');
		expect(link.textContent).toContain('Crawler status. Open Insights.');
		expect(link.querySelector('svg[aria-hidden="true"]')).toBeTruthy();
	});

	it('formats the server count with the compact formatter', () => {
		pill({ kind: 'crawling', ...none, searchable: 1_234_567 });
		expect(screen.getByTestId('status-pill-count').textContent).toBe('· 1.2M searchable');
	});

	it('shows paused with the count', () => {
		pill({ kind: 'paused', ...none, searchable: 2500 });
		expect(screen.getByTestId('status-pill-text').textContent).toBe('Paused');
		expect(screen.getByTestId('status-pill-count').textContent).toBe('· 2.5K searchable');
	});

	it('draws Ready with a mark of its own, not the one for paused', () => {
		const icon = (kind: 'idle' | 'paused') => {
			const { container, unmount } = pill({ kind, ...none });
			const drawn = container.querySelector('svg')!.innerHTML;
			unmount();
			return drawn;
		};
		expect(icon('idle')).not.toBe(icon('paused'));
	});

	it('says VPN down as protection, with the count and an announced explanation', () => {
		pill({ kind: 'vpn_down', ...none, searchable: 2500 });
		expect(screen.getByTestId('status-pill').dataset.state).toBe('vpn_down');
		expect(screen.getByTestId('status-pill-text').textContent).toBe('VPN down');
		expect(screen.getByTestId('status-pill-count').textContent).toBe('· 2.5K searchable');
		expect(screen.getByTestId('status-pill-announce').textContent).toBe(
			'Crawling stopped to keep your traffic on the VPN. It resumes on its own when the VPN is back.'
		);
		// Not the warning tone: nothing for the person to fix.
		expect(screen.getByTestId('status-pill').className).not.toContain('warning');
	});

	it('leads to the question while the first crawl waits for it', () => {
		pill({ kind: 'waiting', ...none });
		expect(screen.getByTestId('status-pill-text').textContent).toBe('Waiting for you');
		expect(screen.getByTestId('status-pill').getAttribute('href')).toBe('/welcome?next=/');
		expect(screen.getByTestId('status-pill-announce').textContent).toContain('do you use a VPN?');
	});

	it('leads to how to restart while the first crawl waits for that', () => {
		pill({ kind: 'waiting', waits: 'restart', ...none });
		expect(screen.getByTestId('status-pill').getAttribute('href')).toBe('/welcome?next=/');
		expect(screen.getByTestId('status-pill-announce').textContent).toContain('Lodestar restarts');
	});

	it('counts searchable torrents, the figure Search and Insights show', () => {
		pill({ kind: 'idle', ...none, searchable: 1 });
		expect(screen.getByTestId('status-pill-count').textContent).toBe('· 1 searchable');
	});

	it('shows zero as 0, and leaves an unknown count out', () => {
		const { unmount } = pill({ kind: 'idle', ...none, searchable: 0 });
		expect(screen.getByTestId('status-pill-count').textContent).toBe('· 0 searchable');
		unmount();
		pill({ kind: 'idle', ...none, searchable: null });
		expect(screen.queryByTestId('status-pill-count')).toBeNull();
		expect(screen.getByTestId('status-pill-text').textContent).toBe('Ready');
	});

	it('shows rebuild progress from the server numbers', () => {
		pill({ kind: 'rebuilding', searchable: null, done: 1500, total: 20000 });
		expect(screen.getByTestId('status-pill-text').textContent).toBe('Rebuilding index');
		expect(screen.getByTestId('status-pill-count').textContent).toBe('· 1,500 of 20,000');
	});

	it.each([
		['unknown', 'Crawler status'],
		['connecting', 'Connecting…'],
		['reconnecting', 'Reconnecting'],
		['busy', 'Server busy'],
		['failed', 'Index rebuild failed']
	] as const)('shows %s as words with no count', (kind, words) => {
		pill({ kind, ...none });
		expect(screen.getByTestId('status-pill-text').textContent).toBe(words);
		expect(screen.queryByTestId('status-pill-count')).toBeNull();
		expect(screen.getByTestId('status-pill').getAttribute('data-state')).toBe(kind);
	});

	it('names the time base of the warming-up counts (DR-a-06)', () => {
		pill({ kind: 'warming', ...none, searchable: 2208, found: 0, stored: 0 });
		expect(screen.getByTestId('status-pill-text').textContent).toBe('Warming up');
		expect(screen.getByTestId('status-pill-count').textContent).toBe(
			'· since start: 0 harvested · 0 stored'
		);
	});

	it('keeps the same reserved width as the stand-in (X-shell-pill-width)', () => {
		pill({ kind: 'paused', ...none, searchable: 2500 });
		expect(screen.getByTestId('status-pill').classList.contains('pw')).toBe(true);
		// The class is what holds the width: 200 px from the `large` variant up.
		const css = readFileSync(resolve(process.cwd(), 'src/app.css'), 'utf8');
		expect(css).toMatch(/\.pw\s*\{\s*@variant large\s*\{\s*min-width: 200px;/);
	});

	it.each([
		['crawling', 'stalled'],
		['stalled', 'crawling'],
		['crawling', 'restart'],
		['vpn_down', 'idle']
	] as const)('keeps the keyboard focus from %s to %s', async (from, to) => {
		const { rerender } = pill({ kind: from, ...none });
		const link = screen.getByTestId('status-pill');
		link.focus();
		await rerender({ state: { kind: to, ...none } });
		expect(link.dataset.state).toBe(to);
		expect(document.activeElement).toBe(link);
	});

	describe('the explanation', () => {
		const to = (kind: PillState['kind']) => ({ state: { kind, ...none } as PillState });
		const tip = () => screen.queryByRole('tooltip');
		const opened = () => waitFor(() => expect(tip()).toBeTruthy(), { timeout: 10_000 });
		const gone = () => waitFor(() => expect(tip()).toBeNull(), { timeout: 10_000 });
		const link = () => screen.getByTestId('status-pill');

		it('opens again only when the pill is reached again, not when its words come back', async () => {
			const { rerender } = render(StatusPill, to('stalled'));
			link().focus();
			await opened();
			await rerender(to('crawling'));
			await gone();
			link().blur();
			await rerender(to('stalled'));
			expect(link().getAttribute('aria-describedby')).toBeNull();
			expect(tip()).toBeNull();
			link().focus();
			await opened();
		});

		it.each([true, false])(
			'drops an opening that was on its way when the words went (they go: %s)',
			async (go) => {
				vi.useFakeTimers();
				try {
					const { rerender } = render(StatusPill, to('stalled'));
					const pointer = (type: string) =>
						link().dispatchEvent(new PointerEvent(type, { pointerType: 'mouse', bubbles: true }));
					pointer('pointerenter');
					pointer('pointermove');
					if (go) await rerender(to('crawling'));
					await vi.advanceTimersByTimeAsync(1_000);
					if (go) {
						pointer('pointerleave');
						await rerender(to('stalled'));
						await vi.advanceTimersByTimeAsync(1_000);
					}
					// While they stay, the same pointer opens it.
					expect(link().hasAttribute('aria-describedby')).toBe(!go);
				} finally {
					vi.useRealTimers();
				}
			}
		);

		it('is announced, not opened, when the words arrive under the focus', async () => {
			const { rerender } = render(StatusPill, to('crawling'));
			link().focus();
			await rerender(to('stalled'));
			expect(screen.getByTestId('status-pill-announce').textContent).not.toBe('');
			expect(tip()).toBeNull();
		});
	});
});
