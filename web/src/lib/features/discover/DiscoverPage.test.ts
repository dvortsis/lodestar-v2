import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { tick } from 'svelte';
import { ApiError } from '$lib/api/client';
import { keys } from '$lib/keys';
import { stubLayout } from '$lib/ui/lists/testing/layout';

const get = vi.hoisted(() => vi.fn());
const goto = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (orig) => ({
	...(await orig<typeof import('$lib/api/client')>()),
	api: { get }
}));
vi.mock('$app/navigation', () => ({ goto }));

import DiscoverPage from './DiscoverPage.svelte';
import { group, hit, hash, newest, response, unavailable, type DiscoverResponse } from './testing';
import { TYPES, type ContentType } from './tabs';

beforeAll(() => stubLayout(720));
/** The page scrolls the list: jsdom has the event but not the scrolling. */
async function scrollPage(y: number) {
	vi.stubGlobal('scrollY', y);
	await fireEvent.scroll(window);
}
afterEach(() => vi.unstubAllGlobals());

type Query = { type?: string; cursor?: string };
let handler: (query: Query) => DiscoverResponse | Promise<DiscoverResponse>;
let settings: unknown;

beforeEach(() => {
	handler = () => response();
	settings = { fields: { show_adult: { value: false } } };
	get.mockReset();
	goto.mockReset();
	get.mockImplementation(async (path: string, opts?: { query?: Query }) => {
		if (path === '/settings/{section}') {
			if (settings instanceof Error) throw settings;
			return settings;
		}
		return handler(opts?.query ?? {});
	});
});
afterEach(() => {
	cleanup();
	vi.useRealTimers();
});

const discoverCalls = () =>
	get.mock.calls.filter(([p]) => p === '/discover').map(([, o]) => o?.query ?? {});
const mount = (search = '') => render(DiscoverPage, { search: new URLSearchParams(search) });
const apiError = (status: number, code: string) => new ApiError(status, code, code);
/** A deadline for waits on the page's own async work, long enough for a slow CI runner. */
const WAIT = { timeout: 10_000 };

describe('tabs and URL state', () => {
	it('asks for every type when type is absent, and marks All current', async () => {
		mount();
		await screen.findByTestId('discover-newest-total');
		expect(discoverCalls()).toEqual([{}]);
		const all = screen.getByTestId('discover-tab-all');
		expect(all.getAttribute('aria-current')).toBe('page');
		expect(screen.getByRole('navigation', { name: 'Type' })).toBeTruthy();
		expect(all.getAttribute('href')).toBe('/discover');
		expect(screen.getByTestId('discover-tab-movie').getAttribute('href')).toBe(
			'/discover?type=movie'
		);
	});

	it('asks for a known tab and marks it current, keeping density on the links', async () => {
		mount('type=music&density=compact');
		await screen.findByTestId('discover-newest-total');
		expect(discoverCalls()).toEqual([{ type: 'music' }]);
		expect(screen.getByTestId('discover-tab-music').getAttribute('aria-current')).toBe('page');
		expect(screen.getByTestId('discover-tab-all').getAttribute('aria-current')).toBeNull();
		expect(screen.getByTestId('discover-tab-tv').getAttribute('href')).toBe(
			'/discover?type=tv&density=compact'
		);
	});

	it('restarts from the first page when the tab changes', async () => {
		const view = mount('type=movie');
		await screen.findByTestId('discover-newest-total');
		handler = () => response({ newest: newest({ hits: [hit(9)], type: 'tv' }) });
		await view.rerender({ search: new URLSearchParams('type=tv') });
		await screen.findByTestId(`discover-row-${hash(9)}`);
		expect(discoverCalls()).toEqual([{ type: 'movie' }, { type: 'tv' }]);
	});

	it('shows "That type doesn\'t exist" with a link to All on unknown_type', async () => {
		handler = () => {
			throw apiError(400, 'unknown_type');
		};
		mount('type=bogus');
		await screen.findByRole('heading', { name: "That type doesn't exist" });
		expect(screen.getByRole('link', { name: 'Show all types' }).getAttribute('href')).toBe(
			'/discover'
		);
	});

	it('links "See all in Search" to the query Newest runs', async () => {
		mount('type=movie');
		const link = await screen.findByTestId('discover-see-all');
		expect(link.getAttribute('href')).toBe('/search?q=type%3Amovie&sort=-discovered');
	});

	describe('the current tab past the edge of a narrow strip (DR-a-17)', () => {
		// jsdom has no layout: the strip is 320 px wide and its tabs `width` px each, one after
		// another, moved left by the strip's scroll position `left`. scrollBy moves it.
		const scrollBy = vi.fn();
		let rects: ReturnType<typeof vi.spyOn>;
		let width: number;
		let left: number;
		// The web fonts: `document.fonts.ready` resolves when a test calls `fontsLoaded`.
		let fontsLoaded: () => void;
		let ready: Promise<void>;
		beforeEach(() => {
			width = 70;
			left = 0;
			ready = new Promise<void>((done) => (fontsLoaded = done));
			Object.defineProperty(document, 'fonts', { configurable: true, value: { ready } });
			scrollBy.mockReset();
			scrollBy.mockImplementation((to: { left: number }) => (left += to.left));
			Object.defineProperty(HTMLElement.prototype, 'scrollBy', {
				configurable: true,
				value: scrollBy
			});
			Object.defineProperty(HTMLElement.prototype, 'scrollLeft', {
				configurable: true,
				get(this: Element) {
					return this.tagName === 'NAV' ? left : 0;
				},
				set(this: Element, to: number) {
					if (this.tagName === 'NAV') left = to;
				}
			});
			rects = vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
				this: Element
			) {
				const at = (x: number, w: number) => new DOMRect(x, 0, w, 44);
				if (this.tagName === 'NAV') return at(0, 320);
				const id = this.getAttribute('data-testid')?.replace('discover-tab-', '');
				const i = [null, ...TYPES].indexOf(id === 'all' ? null : (id as ContentType));
				return i >= 0 && id ? at(i * width - left, width) : at(0, 0);
			});
		});
		afterEach(() => {
			rects.mockRestore();
			delete (HTMLElement.prototype as { scrollBy?: unknown }).scrollBy;
			delete (HTMLElement.prototype as { scrollLeft?: unknown }).scrollLeft;
			delete (document as { fonts?: unknown }).fonts;
		});
		const strip = () => screen.getByRole('navigation', { name: 'Type' });
		/** The fonts swap in, widening the tabs, and every check waiting on them has run. */
		const fontsSwapIn = async (w: number) => {
			width = w;
			fontsLoaded();
			await ready; // the page's own check was queued on `ready` first, so it has run
			await tick();
		};

		it('scrolls the strip so the tab shows whole and clear of the fade', async () => {
			mount('type=other'); // the 12th tab: 770 to 840 px
			await screen.findByTestId('discover-newest-total');
			expect(scrollBy).toHaveBeenCalledTimes(1);
			const fade =
				parseFloat(
					getComputedStyle(screen.getByRole('navigation', { name: 'Type' })).scrollPaddingInlineEnd
				) || 0;
			expect(scrollBy).toHaveBeenCalledWith({ left: 840 - 320 + fade });
		});

		it('scrolls to the Adult tab once it arrives with the settings answer', async () => {
			settings = { fields: { show_adult: { value: true } } };
			mount('type=adult'); // the 13th tab: 840 to 910 px
			await screen.findByTestId('discover-tab-adult');
			await waitFor(() => expect(scrollBy).toHaveBeenCalledTimes(1));
			expect(scrollBy.mock.calls[0]![0].left).toBeGreaterThanOrEqual(910 - 320);
		});

		it('leaves the strip alone when the current tab is already in view', async () => {
			mount('type=tv');
			await screen.findByTestId('discover-newest-total');
			expect(scrollBy).not.toHaveBeenCalled();
		});

		describe('when the Adult tab arrives after the strip was shown', () => {
			// The settings answer waits until a test calls `answer`.
			let answer: (value: unknown) => void;
			beforeEach(() => {
				settings = new Promise((done) => (answer = done));
			});
			const adultArrives = async () => {
				answer({ fields: { show_adult: { value: true } } });
				await screen.findByTestId('discover-tab-adult', {}, WAIT);
				await tick();
			};

			it("keeps the user's scroll when the user scrolled the strip first", async () => {
				mount('type=other');
				await screen.findByTestId('discover-newest-total', {}, WAIT);
				expect(scrollBy).toHaveBeenCalledTimes(1);
				strip().scrollLeft = 0; // the user scrolls back to the start
				await adultArrives();
				expect(scrollBy).toHaveBeenCalledTimes(1);
				expect(left).toBe(0);
			});

			it('still shows the current tab on a strip the user left alone', async () => {
				mount('type=other');
				await screen.findByTestId('discover-newest-total', {}, WAIT);
				expect(scrollBy).toHaveBeenCalledTimes(1);
				width = 80; // the tabs widen before the answer: the 12th tab now ends at 960 px
				await adultArrives();
				await waitFor(() => expect(scrollBy).toHaveBeenCalledTimes(2), WAIT);
				expect(left).toBeGreaterThanOrEqual(960 - 320);
			});

			it('shows a link to the Adult tab once it arrives, even after the user scrolled', async () => {
				mount('type=adult'); // the 13th tab: 840 to 910 px
				await screen.findByTestId('discover-newest-total', {}, WAIT);
				strip().scrollLeft = 30;
				await adultArrives();
				await waitFor(() => expect(scrollBy).toHaveBeenCalledTimes(1), WAIT);
				expect(left).toBeGreaterThanOrEqual(910 - 320);
			});
		});

		it('shows a new current tab even after the user scrolled the strip', async () => {
			const { rerender } = mount('type=tv');
			await screen.findByTestId('discover-newest-total', {}, WAIT);
			strip().scrollLeft = 30; // the user scrolls a little; TV stays in view
			await rerender({ search: new URLSearchParams('type=other') });
			await waitFor(() => expect(scrollBy).toHaveBeenCalledTimes(1), WAIT);
			expect(left).toBeGreaterThanOrEqual(840 - 320);
		});

		it('still skips the font check after showing a new tab once the user has scrolled', async () => {
			const { rerender } = mount('type=tv');
			await screen.findByTestId('discover-newest-total', {}, WAIT);
			strip().scrollLeft = 30;
			await rerender({ search: new URLSearchParams('type=other') });
			await waitFor(() => expect(scrollBy).toHaveBeenCalledTimes(1), WAIT);
			const shown = left;
			await fontsSwapIn(80); // Other would now end at 960 px, past the edge
			expect(scrollBy).toHaveBeenCalledTimes(1);
			expect(left).toBe(shown);
		});

		describe('once the web fonts load', () => {
			it('checks again and scrolls the wider tab into view', async () => {
				mount('type=other');
				await screen.findByTestId('discover-newest-total');
				expect(scrollBy).toHaveBeenCalledTimes(1);
				await fontsSwapIn(80); // the 12th tab now ends at 960 px
				expect(scrollBy).toHaveBeenCalledTimes(2);
				expect(left).toBeGreaterThanOrEqual(960 - 320);
			});

			it("skips the check once the user has scrolled the strip, keeping the user's scroll", async () => {
				mount('type=other');
				await screen.findByTestId('discover-newest-total');
				expect(scrollBy).toHaveBeenCalledTimes(1);
				strip().scrollLeft = 0; // the user scrolls back to the start
				await fontsSwapIn(80);
				expect(scrollBy).toHaveBeenCalledTimes(1);
				expect(left).toBe(0);
			});

			it('checks again after the Adult tab arrives', async () => {
				settings = { fields: { show_adult: { value: true } } };
				mount('type=adult');
				await screen.findByTestId('discover-tab-adult');
				await waitFor(() => expect(scrollBy).toHaveBeenCalledTimes(1));
				await fontsSwapIn(80); // the 13th tab now ends at 1040 px
				expect(scrollBy).toHaveBeenCalledTimes(2);
				expect(left).toBeGreaterThanOrEqual(1040 - 320);
			});

			it('skips the check after the Adult tab arrives once the user has scrolled', async () => {
				settings = { fields: { show_adult: { value: true } } };
				mount('type=adult');
				await screen.findByTestId('discover-tab-adult');
				await waitFor(() => expect(scrollBy).toHaveBeenCalledTimes(1));
				strip().scrollLeft = 0;
				await fontsSwapIn(80);
				expect(scrollBy).toHaveBeenCalledTimes(1);
				expect(left).toBe(0);
			});

			it('skips the check when the user scrolled before the Adult tab arrived', async () => {
				// The settings answer comes after the user's scroll; the strip checks again when the
				// Adult tab arrives, and that run must not take the user's position as its own.
				let answer!: (value: unknown) => void;
				settings = new Promise((done) => (answer = done));
				mount('type=tv'); // the 3rd tab (TV): 140 to 210 px, in view
				await screen.findByTestId('discover-newest-total');
				expect(scrollBy).not.toHaveBeenCalled();
				strip().scrollLeft = 30; // the user scrolls a little; TV stays in view
				answer({ fields: { show_adult: { value: true } } });
				await screen.findByTestId('discover-tab-adult');
				await fontsSwapIn(120); // TV would now end at 360 − 30 = 330 px, past the edge
				expect(scrollBy).not.toHaveBeenCalled();
				expect(left).toBe(30);
			});
		});
	});
});

describe('the Adult tab', () => {
	it('is shown only when show_adult is true', async () => {
		settings = { fields: { show_adult: { value: true } } };
		mount();
		expect(await screen.findByTestId('discover-tab-adult')).toBeTruthy();
	});

	it('is absent when show_adult is false', async () => {
		mount();
		await screen.findByTestId('discover-newest-total');
		await waitFor(() => expect(get).toHaveBeenCalledWith('/settings/{section}', expect.anything()));
		expect(screen.queryByTestId('discover-tab-adult')).toBeNull();
	});

	it('is absent when settings cannot be read', async () => {
		settings = apiError(500, 'internal');
		mount();
		await screen.findByTestId('discover-newest-total');
		expect(screen.queryByTestId('discover-tab-adult')).toBeNull();
	});

	it('explains an empty adult tab from the server notice, never as zero', async () => {
		handler = () =>
			response({
				newest: newest({ hits: [], total: 0, notices: ['adult_hidden'], type: 'adult' })
			});
		mount('type=adult');
		await screen.findByText(/Adult content is hidden/);
		expect(screen.getByRole('link', { name: 'Open settings' }).getAttribute('href')).toBe(
			'/settings/content'
		);
		expect(screen.queryByTestId('discover-newest-total')).toBeNull();
		expect(screen.queryByText('Nothing discovered yet')).toBeNull();
	});
});

describe('Newest', () => {
	it('shows the exact total, and ≈ with the compact form when approximate', async () => {
		handler = () => response({ newest: newest({ total: 1284 }) });
		const view = mount();
		expect((await screen.findByTestId('discover-newest-total')).textContent).toBe('1,284');
		view.unmount();
		handler = () => response({ newest: newest({ total: 2_400_000, total_approx: true }) });
		mount();
		await waitFor(() =>
			expect(screen.getByTestId('discover-newest-total').textContent).toBe('≈\u00A02.4M')
		);
	});

	it('sends type with the cursor, appends the next page, and stops at a null cursor', async () => {
		const first = Array.from({ length: 50 }, (_, i) => hit(i + 1));
		handler = (q) =>
			q.cursor
				? response({ newest: newest({ hits: [hit(51), hit(52)], total: 52, next_cursor: null }) })
				: response({ newest: newest({ hits: first, total: 52, next_cursor: 'c1' }) });
		mount('type=movie');
		await screen.findByTestId('discover-newest-total');
		await scrollPage(100_000);
		await waitFor(() => expect(discoverCalls()).toContainEqual({ type: 'movie', cursor: 'c1' }));
		await waitFor(() => expect(screen.getByRole('listbox').getAttribute('aria-busy')).toBeNull());
		expect(discoverCalls().filter((q) => q.cursor)).toHaveLength(1);
	});

	it('starts over, with a notice, when the cursor expired', async () => {
		// jsdom's does nothing, and the list would take the reader's old place for its own top.
		vi.stubGlobal('scrollTo', (_: number, y: number) => void scrollPage(y));
		let calls = 0;
		let expired = false;
		handler = (q) => {
			if (q.cursor && !expired) {
				expired = true;
				throw apiError(410, 'cursor_expired');
			}
			if (q.cursor) return response({ newest: newest({ hits: [hit(99)], total: 80 }) });
			calls++;
			return response({
				newest: newest({
					hits: Array.from({ length: 50 }, (_, i) => hit(i + 1)),
					total: 80,
					next_cursor: 'c1'
				})
			});
		};
		mount();
		await screen.findByTestId('discover-newest-total');
		await scrollPage(100_000);
		expect((await screen.findByTestId('discover-restarted')).textContent).toMatch(
			/started again from the top/
		);
		await waitFor(() => expect(calls).toBe(2));
		// The restart lands once; it is not aborted by a re-armed load-more (no request loop).
		// The reader is taken to its top, so page 2 waits until they scroll down again; then it is appended
		// (a loop would keep aborting it).
		await waitFor(() => expect(scrollY).toBe(0));
		expect(discoverCalls().filter((q) => q.cursor)).toHaveLength(1);
		await waitFor(
			async () => {
				await scrollPage(100_000);
				expect(screen.getByTestId(`discover-row-${hash(99)}`)).toBeTruthy();
			},
			{ timeout: 10_000 }
		);
		expect(calls).toBe(2);
		expect(discoverCalls().filter((q) => !q.cursor)).toHaveLength(2);
		expect(screen.getByTestId(`discover-row-${hash(1)}`)).toBeTruthy();
	});

	it('keeps the rows, clears hasMore and offers Retry when paging fails', async () => {
		let fail = true;
		handler = (q) => {
			if (q.cursor && fail) throw apiError(0, 'network');
			return q.cursor
				? response({ newest: newest({ hits: [hit(51)], total: 51, next_cursor: null }) })
				: response({
						newest: newest({
							hits: Array.from({ length: 50 }, (_, i) => hit(i + 1)),
							total: 51,
							next_cursor: 'c1'
						})
					});
		};
		mount();
		await screen.findByTestId('discover-newest-total');
		await scrollPage(100_000);
		await screen.findByText(/Couldn't load more torrents/);
		expect(screen.getByTestId(`discover-row-${hash(1)}`)).toBeTruthy();
		const before = discoverCalls().length;
		await tick();
		expect(discoverCalls().length).toBe(before); // no retry loop
		fail = false;
		await fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await waitFor(() => expect(discoverCalls().length).toBe(before + 1));
		await waitFor(() => expect(screen.queryByText(/Couldn't load more torrents/)).toBeNull());
	});

	it("clears another tab's rows when a tab change fails, and Retry loads it", async () => {
		const view = mount();
		await screen.findByTestId(`discover-row-${hash(1)}`);
		handler = () => {
			throw apiError(502, 'http_502');
		};
		await view.rerender({ search: new URLSearchParams('type=movie') });
		await screen.findByText(/Couldn't load Discover/);
		expect(screen.queryByTestId(`discover-row-${hash(1)}`)).toBeNull(); // never under the new tab
		handler = () => response({ newest: newest({ hits: [hit(7)] }) });
		await fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await screen.findByTestId(`discover-row-${hash(7)}`);
	});

	it("never sends one tab's cursor with another tab, and ignores a page that was in flight", async () => {
		let release: () => void = () => {};
		handler = (q) =>
			q.cursor
				? new Promise((resolve) => {
						release = () => resolve(response({ newest: newest({ hits: [hit(90)], total: 80 }) }));
					})
				: response({
						newest: newest({
							hits: q.type ? [hit(70)] : Array.from({ length: 50 }, (_, i) => hit(i + 1)),
							total: q.type ? 1 : 80,
							next_cursor: q.type ? null : 'c1'
						})
					});
		const view = mount();
		await screen.findByTestId('discover-newest-total');
		await scrollPage(100_000);
		await waitFor(() => expect(discoverCalls()).toContainEqual({ cursor: 'c1' }));
		await view.rerender({ search: new URLSearchParams('type=tv') });
		await screen.findByTestId(`discover-row-${hash(70)}`);
		release();
		for (let i = 0; i < 10; i++) await tick(); // let the released page settle
		expect(screen.queryByTestId(`discover-row-${hash(90)}`)).toBeNull();
		expect(discoverCalls().every((q) => !q.cursor || !q.type)).toBe(true);
		expect(discoverCalls().filter((q) => q.type)).toEqual([{ type: 'tv' }]);
	});

	it('says search is off, and where to turn it on, on 503 search_disabled', async () => {
		handler = () => {
			throw apiError(503, 'search_disabled');
		};
		mount();
		await screen.findByRole('heading', { name: 'Search is turned off' });
		expect(screen.getByRole('link', { name: 'Open search settings' }).getAttribute('href')).toBe(
			'/settings/search'
		);
	});

	it('shows 8 skeleton rows before the first answer', async () => {
		handler = () => new Promise(() => {});
		mount();
		expect(screen.getAllByTestId('skeleton').length).toBeGreaterThanOrEqual(8);
		expect(screen.getByRole('heading', { name: 'Newest' })).toBeTruthy();
		expect(document.querySelector('[aria-busy="true"]')).toBeTruthy();
	});

	it('shows the designed empty state on All and on a tab', async () => {
		handler = () => response({ newest: newest({ hits: [], total: 0 }) });
		const view = mount();
		await screen.findByRole('heading', { name: 'Nothing discovered yet' });
		expect(screen.getByRole('link', { name: 'Open Insights' }).getAttribute('href')).toBe(
			'/insights'
		);
		view.unmount();
		mount('type=comic');
		await screen.findByRole('heading', { name: 'No comic torrents yet' });
		expect(screen.getByRole('link', { name: 'Show all types' })).toBeTruthy();
	});

	it('opens the torrent from a row, and only for a real hash', async () => {
		handler = () => response({ newest: newest({ hits: [hit(1), hit(2, { hash: 'nope' })] }) });
		mount('density=compact');
		const row = (await screen.findByTestId(`discover-row-${hash(1)}`)).closest('[role="option"]')!;
		await fireEvent.click(row);
		expect(goto).toHaveBeenCalledWith(`/t/${hash(1)}?density=compact`);
		goto.mockReset();
		await fireEvent.click(screen.getByTestId('discover-row-nope').closest('[role="option"]')!);
		expect(goto).not.toHaveBeenCalled();
	});
});

describe('rows', () => {
	it('shows never-scraped as — with its accessible name', async () => {
		handler = () =>
			response({
				newest: newest({
					hits: [
						hit(1, {
							seeders: null,
							leechers: null,
							trackers_checked: null,
							trackers_reporting: null
						})
					]
				})
			});
		mount();
		const never = await screen.findByTestId(`discover-row-${hash(1)}-never-scraped`);
		expect(never.textContent).toBe('—');
		expect(never.getAttribute('aria-label')).toBe('Never scraped');
	});

	it('shows 0 as 0, not as never scraped', async () => {
		handler = () => response({ newest: newest({ hits: [hit(1, { seeders: 0, leechers: 0 })] }) });
		mount();
		expect((await screen.findByTestId(`discover-row-${hash(1)}-seeders`)).textContent).toBe(
			'0 seeders'
		);
	});

	it('uses the raw name when title is null, and shows the raw name and method when they differ', async () => {
		handler = () =>
			response({
				newest: newest({
					hits: [hit(1, { title: null }), hit(2, { resolved_via: 'files' })]
				})
			});
		mount();
		expect((await screen.findByTestId(`discover-row-${hash(1)}-title`)).textContent).toBe(
			'Raw.Name.1.2160p'
		);
		const second = screen.getByTestId(`discover-row-${hash(2)}`);
		expect(within(second).getByText('Raw.Name.2.2160p')).toBeTruthy();
		expect(within(second).getByText('resolved via files')).toBeTruthy();
	});

	it('labels an empty composition "Not classified yet" and shows the dominant share otherwise', async () => {
		handler = () => response({ newest: newest({ hits: [hit(1, { composition: [] }), hit(2)] }) });
		mount();
		await screen.findByTestId(`discover-row-${hash(1)}`);
		expect(
			within(screen.getByTestId(`discover-row-${hash(1)}`)).getByText('Not classified yet')
		).toBeTruthy();
		expect(
			within(screen.getByTestId(`discover-row-${hash(2)}`)).getByText('82% video')
		).toBeTruthy();
	});

	it('shows bidirectional controls in a torrent name as markers', async () => {
		handler = () =>
			response({
				newest: newest({ hits: [hit(1, { title: null, name: 'invoice\u202Efdp.exe' })] })
			});
		mount();
		expect((await screen.findByTestId(`discover-row-${hash(1)}-title`)).textContent).toBe(
			'invoice<U+202E>fdp.exe'
		);
	});

	it('shows ≈ for estimated swarm counts and the suspect label with an icon and text', async () => {
		handler = () =>
			response({
				newest: newest({ hits: [hit(1, { seeders_approx: true, swarm_suspect: true })] })
			});
		mount();
		expect((await screen.findByTestId(`discover-row-${hash(1)}-seeders`)).textContent).toBe(
			'≈\u00A012 seeders'
		);
		expect(screen.getByTestId(`discover-row-${hash(1)}-suspect`).textContent).toBe(
			'Suspect seeders'
		);
	});

	it("keeps the backfill marker off the row (§10.4: it is the drawer's)", async () => {
		handler = () => response({ newest: newest({ hits: [hit(1, { flags: ['backfill'] })] }) });
		mount();
		const row = await screen.findByTestId(`discover-row-${hash(1)}`);
		expect(within(row).queryByText('First seen during backfill')).toBeNull();
	});

	it('uses the single-line Compact row without the composition bar', async () => {
		mount('density=compact');
		const row = await screen.findByTestId(`discover-row-${hash(1)}`);
		expect(row.querySelector('[data-density="compact"]')).toBeTruthy();
		expect(screen.queryByTestId(`discover-row-${hash(1)}-composition`)).toBeNull();
	});
});

describe('Rising and Recently resolved', () => {
	it('hides a section the server cannot build yet, with no shell and no "coming soon"', async () => {
		mount();
		await screen.findByTestId('discover-newest-total');
		expect(screen.queryByTestId('discover-rising')).toBeNull();
		expect(screen.queryByTestId('discover-resolved')).toBeNull();
		expect(screen.queryByText(/Not available|coming soon/i)).toBeNull();
		expect(document.querySelector('.dsc-grid')?.classList.contains('dsc-solo')).toBe(true);
	});

	it('keeps the side column out while loading, so Newest does not change width', async () => {
		mount();
		expect(screen.queryByTestId('discover-rising')).toBeNull();
		expect(document.querySelector('.dsc-side')).toBeNull();
		await screen.findByTestId('discover-newest-total');
		expect(document.querySelector('.dsc-side')).toBeNull();
	});

	it('hides every needs_* reason, one section at a time', async () => {
		handler = () =>
			response({
				rising: group({ hits: [hit(21)] }),
				recently_resolved: unavailable('needs_resolution_history')
			});
		mount();
		await screen.findByTestId(`discover-rising-${hash(21)}`);
		expect(screen.queryByTestId('discover-resolved')).toBeNull();
		expect(document.querySelector('.dsc-grid')?.classList.contains('dsc-solo')).toBe(false);
	});

	it('hides an unavailable section that gives no reason, rather than showing an empty shell', async () => {
		handler = () => response({ rising: group({ status: 'unavailable', hits: [], reason: null }) });
		mount();
		await screen.findByTestId('discover-newest-total');
		expect(screen.queryByTestId('discover-rising')).toBeNull();
		expect(screen.queryByText(/Not available/)).toBeNull();
	});

	it('keeps a short notice for a reason that is not about unbuilt data', async () => {
		handler = () => response({ rising: unavailable('no_title') });
		mount();
		const notice = await screen.findByTestId('discover-rising-unavailable');
		expect(notice.textContent).toMatch(/without a resolved title/);
	});

	it('offers the one next step when search is off', async () => {
		handler = () => response({ rising: unavailable('search_disabled') });
		mount();
		const notice = await screen.findByTestId('discover-rising-unavailable');
		expect(within(notice).getByRole('link', { name: 'Turn on search' }).getAttribute('href')).toBe(
			'/settings/search'
		);
	});

	it('lists an available section as rows that link to the torrent', async () => {
		handler = () =>
			response({
				rising: group({ hits: [hit(21), hit(22)], truncated: true }),
				recently_resolved: group({ hits: [hit(31)] })
			});
		mount();
		const link = await screen.findByTestId(`discover-rising-${hash(21)}`);
		expect(link.getAttribute('href')).toBe(`/t/${hash(21)}`);
		expect(screen.getByText('Ranked by seeders gained per day over the last week.')).toBeTruthy();
		expect(screen.getByText('More matched than are listed here.')).toBeTruthy();
		expect(screen.getByTestId(`discover-resolved-${hash(31)}`)).toBeTruthy();
	});
});

describe('the first-load reveal', () => {
	const mql = (reduce: boolean) =>
		vi.stubGlobal('matchMedia', (q: string) => ({
			matches: reduce && q.includes('reduce'),
			media: q,
			addEventListener() {},
			removeEventListener() {}
		}));
	afterEach(() => vi.unstubAllGlobals());

	it('reveals at most 8 rows, 80 ms apart, on the first data only', async () => {
		mql(false);
		handler = () =>
			response({ newest: newest({ hits: Array.from({ length: 12 }, (_, i) => hit(i + 1)) }) });
		const view = mount();
		await screen.findByTestId(`discover-row-${hash(1)}`);
		const revealed = () => document.querySelectorAll('.dsc-reveal');
		await waitFor(() => expect(revealed().length).toBeGreaterThan(0));
		expect(revealed().length).toBeLessThanOrEqual(8);
		const last = revealed()[revealed().length - 1] as HTMLElement;
		expect(Number(last.style.getPropertyValue('--i'))).toBeLessThan(8);
		// a later tab change does not reveal again
		await view.rerender({ search: new URLSearchParams('type=tv') });
		await waitFor(() => expect(revealed().length).toBe(0));
	});

	it('does not animate under reduced motion', async () => {
		mql(true);
		mount();
		await screen.findByTestId(`discover-row-${hash(1)}`);
		expect(document.querySelectorAll('.dsc-reveal').length).toBe(0);
	});
});

describe('keyboard', () => {
	it('registers j and k in the discover scope and removes them on unmount', async () => {
		const view = mount();
		await screen.findByTestId('discover-newest-total');
		const mine = () => keys.list().filter((c) => c.scope === 'discover');
		await waitFor(
			() =>
				expect(mine().map((c) => [c.id, c.keys])).toEqual(
					expect.arrayContaining([
						['results.next', ['j']],
						['results.previous', ['k']]
					])
				),
			{ timeout: 10_000 }
		);
		view.unmount();
		expect(mine()).toHaveLength(0);
	});

	it('registers nothing when unmounted before the keys load', async () => {
		const view = mount();
		view.unmount();
		await import('./commands');
		await import('$lib/keys');
		await Promise.resolve();
		expect(keys.list().filter((c) => c.scope === 'discover')).toHaveLength(0);
	});

	it('moves through the rows with j and k', async () => {
		const detach = keys.attach();
		try {
			mount();
			const first = (await screen.findByTestId(`discover-row-${hash(1)}`)).closest<HTMLElement>(
				'[role="option"]'
			)!;
			first.focus();
			await waitFor(() =>
				expect(keys.list().some((c) => c.scope === 'discover' && c.id === 'results.next')).toBe(
					true
				)
			);
			await fireEvent.keyDown(first, { key: 'j' });
			await waitFor(() => expect(document.activeElement?.getAttribute('data-index')).toBe('1'));
			await fireEvent.keyDown(document.activeElement!, { key: 'k' });
			await waitFor(() => expect(document.activeElement?.getAttribute('data-index')).toBe('0'));
		} finally {
			detach();
		}
	});
});

describe('announcements', () => {
	it('announces the count only after a tab switch', async () => {
		const view = mount();
		await screen.findByTestId('discover-newest-total');
		expect(screen.getByTestId('discover-announce').textContent).toBe('');
		handler = () => response({ newest: newest({ hits: [hit(1)], total: 1284 }) });
		await view.rerender({ search: new URLSearchParams('type=movie') });
		await waitFor(() =>
			expect(screen.getByTestId('discover-announce').textContent).toBe('Torrents in Movie: 1,284')
		);
	});
});
