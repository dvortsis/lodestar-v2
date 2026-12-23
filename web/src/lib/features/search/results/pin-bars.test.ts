// What the page's scroll padding and the pinned bars' places come from (jsdom has no layout: the
// heights are given).
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { pinBars } from './commands';

let measure: () => void;
let stop: () => void;
let clear: (was?: number) => void;
const frame = () => document.querySelector<HTMLElement>('[data-page-frame]')!.style;
/** What is covered at the window's top and bottom, for the results. */
const cleared = () => [
	frame().getPropertyValue('--clear-top'),
	frame().getPropertyValue('--clear-bottom')
];

/** One bar of the page: its height, and whether the window is one that pins it. */
function bar(selector: string, height: number, position = 'sticky', bottom = '') {
	const el = document.querySelector<HTMLElement>(selector)!;
	Object.defineProperty(el, 'offsetHeight', { configurable: true, value: height });
	Object.assign(el.style, { position, bottom });
}
beforeEach(() => {
	vi.stubGlobal(
		'ResizeObserver',
		class {
			constructor(run: () => void) {
				measure = run;
			}
			observe() {}
			disconnect() {}
		}
	);
	document.body.innerHTML =
		'<div data-page-frame><search data-search-bar></search><div id="results"><div class="tb"></div><section></section></div></div>';
	({ stop, clear } = pinBars(document.querySelector('section')!));
});
afterEach(() => {
	stop();
	document.body.innerHTML = '';
	vi.unstubAllGlobals();
});

it('adds up what is pinned at the top, for the padding and for what sticks under it', () => {
	bar('[data-search-bar]', 70);
	bar('.tb', 32);
	measure();
	expect(frame().getPropertyValue('--pin-bar')).toBe('70px');
	expect(frame().getPropertyValue('--pin-top')).toBe('102px');
	expect(cleared()).toEqual(['102px', '0px']);
});

it('counts nothing that is not pinned, and measures again when the window changes', () => {
	bar('[data-search-bar]', 70);
	bar('.tb', 32, 'static');
	measure();
	expect(cleared()).toEqual(['70px', '0px']);
	bar('[data-search-bar]', 70, 'static');
	dispatchEvent(new Event('resize'));
	expect(cleared()).toEqual(['0px', '0px']);
});

it('leaves room for the bulk bar and the gap under it', () => {
	document.querySelector('section')!.innerHTML = '<div class="bb"></div>';
	bar('.bb', 50, 'sticky', '8px');
	measure();
	expect(cleared()).toEqual(['0px', '58px']);
});

it('adds the new-results banner for the rows, not for what sticks', () => {
	document.querySelector('section')!.innerHTML = '<div class="lv-banner"></div>';
	bar('[data-search-bar]', 70);
	bar('.lv-banner', 58);
	measure();
	expect(frame().getPropertyValue('--pin-top')).toBe('70px');
	expect(cleared()).toEqual(['128px', '0px']);
});

it('leaves the page itself alone: focus in the bars must not scroll it', () => {
	bar('[data-search-bar]', 70);
	measure();
	expect(document.documentElement.style.scrollPadding).toBe('');
});

it('brings what has focus out from under the bars, and nothing that is out of sight or pinned', () => {
	const scroll = vi.fn();
	vi.stubGlobal('scrollBy', scroll);
	document.querySelector('section')!.innerHTML =
		'<button id="row"></button><div class="bb"><button id="bulk"></button></div>';
	bar('[data-search-bar]', 70);
	bar('.bb', 50, 'sticky', '8px');
	measure();
	const at = (id: string, top: number, height = 20) => {
		const el = document.getElementById(id)!;
		el.getBoundingClientRect = () => new DOMRect(0, top, 100, height);
		el.focus();
		scroll.mockClear();
		clear();
		return scroll.mock.calls.map((c) => c[1]);
	};
	expect(at('row', 40)).toEqual([-30]); // under the bars
	expect(at('row', 300)).toEqual([]);
	expect(at('row', innerHeight - 40)).toEqual([38]); // under the bulk bar
	expect(at('row', -100)).toEqual([]);
	expect(at('row', innerHeight + 5)).toEqual([]);
	expect(at('row', 60, 2000)).toEqual([-10]); // taller than the room: its start
	expect(at('bulk', innerHeight - 40)).toEqual([]);
});

it('counts the box over the toolbar once, not on top of it', () => {
	document
		.getElementById('results')!
		.insertAdjacentHTML('afterbegin', '<div class="sticky"></div>');
	bar('[data-search-bar]', 70);
	bar('.tb', 32);
	bar('#results > .sticky', 90);
	measure();
	expect(cleared()).toEqual(['160px', '0px']);
});

it('moves nothing taller than the room when something is pinned: the results as a whole', () => {
	const scroll = vi.fn();
	vi.stubGlobal('scrollBy', scroll);
	bar('[data-search-bar]', 70);
	measure();
	const results = document.getElementById('results')!;
	results.tabIndex = -1;
	results.getBoundingClientRect = () => new DOMRect(0, -1300, 100, 4000);
	results.focus();
	scroll.mockClear();
	clear(70);
	expect(scroll).not.toHaveBeenCalled();
});
