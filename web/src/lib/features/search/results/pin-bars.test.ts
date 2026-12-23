// What the page's scroll padding and the pinned bars' places come from (jsdom has no layout: the
// heights are given).
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { pinBars } from './commands';

let measure: () => void;
let stop: () => void;
const root = document.documentElement.style;
const frame = () => document.querySelector<HTMLElement>('[data-page-frame]')!.style;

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
	stop = pinBars(document.querySelector('section')!);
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
	expect(root.scrollPadding).toBe('102px 0 0px');
});

it('counts nothing that is not pinned, and measures again when the window changes', () => {
	bar('[data-search-bar]', 70);
	bar('.tb', 32, 'static');
	measure();
	expect(root.scrollPadding).toBe('70px 0 0px');
	bar('[data-search-bar]', 70, 'static');
	dispatchEvent(new Event('resize'));
	expect(root.scrollPadding).toBe('0px 0 0px');
});

it('leaves room for the bulk bar and the gap under it', () => {
	document.querySelector('section')!.innerHTML = '<div class="bb"></div>';
	bar('.bb', 50, 'sticky', '8px');
	measure();
	expect(root.scrollPadding).toBe('0px 0 58px');
});

it('leaves what lies over the rows alone to the rows', () => {
	document.querySelector('section')!.innerHTML = '<div class="lv-banner"></div>';
	bar('[data-search-bar]', 70);
	bar('.lv-banner', 58);
	measure();
	expect(root.scrollPadding).toBe('70px 0 0px');
	expect(frame().getPropertyValue('--pin-over')).toBe('58px');
});

it('keeps the room the restart tray made', () => {
	document.body.style.paddingBottom = '140px';
	measure();
	expect(root.scrollPadding).toBe('0px 0 140px');
	document.body.style.paddingBottom = '';
});

it('takes the padding away with the panel', () => {
	bar('[data-search-bar]', 70);
	measure();
	stop();
	expect(root.scrollPadding).toBe('');
	dispatchEvent(new Event('resize'));
	expect(root.scrollPadding).toBe('');
});

it('counts the box over the toolbar once, not on top of it', () => {
	document
		.getElementById('results')!
		.insertAdjacentHTML('afterbegin', '<div class="sticky"></div>');
	bar('[data-search-bar]', 70);
	bar('.tb', 32);
	bar('#results > .sticky', 90);
	measure();
	expect(root.scrollPadding).toBe('160px 0 0px');
});
