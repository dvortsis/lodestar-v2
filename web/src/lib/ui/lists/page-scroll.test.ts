// The arithmetic of page scroll, on a stand-in for the window and the virtualiser (jsdom has no
// layout). The real browser's part is e2e/results-scroll.routes.test.ts.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createPageScroll } from './page-scroll.svelte';

const ROW = 64;
let y = 0;
/** Where the list starts in the page, and the page's height. */
let top = 300;
let page = 10_000;
let resized: () => void;
let el: HTMLElement;
let scroll: ReturnType<typeof createPageScroll>;
let detach: () => void;

/** The browser: the position is held inside the page, and a shorter page pulls it back. */
const clamp = (to: number) => (y = Math.max(0, Math.min(to, page - 800)));
beforeEach(() => {
	[y, top, page] = [0, 300, 10_000];
	vi.stubGlobal('innerHeight', 800);
	Object.defineProperty(window, 'scrollY', { configurable: true, get: () => y });
	vi.stubGlobal('scrollTo', (_: number, to: number) => clamp(to));
	vi.stubGlobal(
		'ResizeObserver',
		class {
			constructor(run: () => void) {
				resized = run;
			}
			observe() {}
			disconnect() {}
		}
	);
	el = document.createElement('div');
	el.getBoundingClientRect = () => new DOMRect(0, top - y, 800, 0);
	// jsdom doesn't take the shorthand apart.
	const style = document.documentElement.style as unknown as Record<string, string>;
	[style.scrollPaddingTop, style.scrollPaddingBottom] = ['100px', '50px'];
	vi.stubGlobal('getComputedStyle', () => style);
	scroll = createPageScroll();
	detach = scroll.attach(el);
});
afterEach(() => {
	detach();
	vi.unstubAllGlobals();
});

/** The user scrolls. */
const go = (to: number) => {
	clamp(to);
	dispatchEvent(new Event('scroll'));
};
type Virt = Parameters<typeof scroll.reveal>[0];
/** What the virtualiser answers for `keys`, a row each. */
function virt(keys: string[]): Virt {
	const rows = keys.map((key, index) => ({
		key,
		index,
		lane: 0,
		size: ROW,
		start: scroll.top + index * ROW,
		end: scroll.top + (index + 1) * ROW
	}));
	return {
		options: { scrollMargin: scroll.top },
		getTotalSize: () => rows.length * ROW,
		getVirtualItems: () => rows,
		measurementsCache: rows
	} as unknown as Virt;
}
const names = (n: number, from = 0) => Array.from({ length: n }, (_, i) => `r${from + i}`);
const keep = (keys: string[], fresh = false) => scroll.keep(virt(keys), keys, (k) => k, fresh);

describe('something above the list changes', () => {
	it('moves the page by as much while the reader is in the rows', () => {
		go(1000);
		top += 74;
		resized();
		expect(y).toBe(1074);
		top -= 74;
		resized();
		expect(y).toBe(1000);
	});

	it('leaves the page alone while the reader is above the rows', () => {
		go(200);
		top += 74;
		resized();
		expect(y).toBe(200);
	});

	it('moves once when the browser has already pulled a shorter page back', () => {
		page = 2000;
		go(1200); // the page's end
		top -= 74;
		page -= 74;
		clamp(y); // the browser's own part: 1126
		dispatchEvent(new Event('scroll'));
		resized();
		expect(y).toBe(1126);
	});
});

describe('rows come in above', () => {
	it('keeps the row on screen where it is', () => {
		go(1000);
		keep(names(40));
		keep(['a', 'b', 'c', ...names(40)]);
		expect(y).toBe(1000 + 3 * ROW);
	});

	it('goes by the first row on screen, not by one kept mounted above it', () => {
		// The active row stays mounted wherever the reader is: here r0, far above.
		go(1000);
		keep(names(40));
		keep([...names(5), 'a', 'b', 'c', ...names(35, 5)]);
		expect(y).toBe(1000 + 3 * ROW);
	});

	it('leaves a reader above the rows, a list that starts over and a row that is gone', () => {
		keep(names(40));
		keep(['a', ...names(40)]);
		expect(y).toBe(0);
		go(1000);
		keep(names(40));
		keep(['a', ...names(40)], true);
		expect(y).toBe(1000);
		keep(names(40, 100));
		expect(y).toBe(1000);
	});
});

describe('bringing a row in', () => {
	const rows = names(100);
	it('stops at the pinned bars going up and at the bottom padding going down', () => {
		go(3000);
		scroll.reveal(virt(rows), 10);
		expect(y).toBe(300 + 10 * ROW - 100);
		scroll.reveal(virt(rows), 40);
		expect(y).toBe(300 + 41 * ROW + 50 - 800);
	});

	it('does not move for a row that shows whole', () => {
		go(1000);
		scroll.reveal(virt(rows), 14);
		expect(y).toBe(1000);
	});

	it('stops at the last row, not at the end of a page that goes on under it', () => {
		page = 20_000;
		scroll.reveal(virt(rows), 99);
		expect(y).toBe(300 + 100 * ROW + 50 - 800);
	});

	it('shows the start of a row taller than the room', () => {
		vi.stubGlobal('innerHeight', 180);
		go(3000);
		scroll.reveal(virt(rows), 20);
		expect(y).toBe(300 + 20 * ROW - 100);
	});
});

describe('a new list', () => {
	it('goes back to its first row, unless what is above it is on screen', () => {
		go(1000);
		scroll.reset();
		expect(y).toBe(200);
		go(120);
		scroll.reset();
		expect(y).toBe(120);
	});
});

it('gives the room rows show in, and puts the browser’s anchoring back when it goes', () => {
	expect(scroll.height()).toBe(650);
	expect(document.documentElement.style.overflowAnchor).toBe('none');
	detach();
	expect(document.documentElement.style.overflowAnchor).toBe('');
});
