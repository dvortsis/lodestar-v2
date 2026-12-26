// Larger text, for tests: which one to use. The type scale is in px (tokens.css §8), so text and rem
// sizes grow apart.
// - Larger text from the first paint, as a reader has it: `enlarge`. What measures itself as it loads
//   (the lists) needs this one.
// - Larger text on a page that's already open, headings included: `enlargeText`.
// - A larger default font size on a page that's already open: `enlargeRoot`.
import type { Page } from '@playwright/test';

/** Text at `n` times its size, headings and text with no size of its own included, and the reader's own
 *  line height: the tokens every line is set in. */
export const enlarge = (page: Page, n: number) =>
	page.addInitScript((n) => {
		const sizes = {
			caption: [12, 16],
			small: [13, 18],
			body: [14, 20],
			'body-lg': [16, 24],
			title: [20, 26],
			display: [28, 32]
		};
		const css = Object.entries(sizes).map(
			([k, [size, line]]) =>
				`--text-${k}:${size! * n}px!important;--text-${k}--line-height:${line! * n}px!important`
		);
		const add = () => {
			const style = document.createElement('style');
			style.textContent = `:root{${css.join(';')}}body{font-size:${n * 100}%!important}`;
			document.documentElement.append(style);
		};
		if (document.documentElement) add();
		else document.addEventListener('readystatechange', add, { once: true });
	}, n);

/** A browser's text-only zoom: every `--text-*` size and its line height, and text with no size of its
 *  own, `factor` times as large. */
export async function enlargeText(page: Page, factor: number): Promise<void> {
	await page.evaluate((by) => {
		const now = getComputedStyle(document.documentElement);
		const steps = ['caption', 'small', 'body', 'body-lg', 'title', 'display'];
		const sizes = steps
			.flatMap((s) => [`--text-${s}`, `--text-${s}--line-height`])
			.map((name) => {
				const px = parseFloat(now.getPropertyValue(name));
				if (!(px > 0)) throw new Error(`${name} isn't a size: the scale in tokens.css changed`);
				return `${name}:${px * by}px!important`;
			});
		// A stylesheet, as the theme code clears the root's own `style` when the Appearance answer comes.
		// What sets no size inherits the body's; not the root's, which would grow every rem.
		const style = document.createElement('style');
		style.textContent = `:root{${sizes.join(';')}}body{font-size:${by * 100}%!important}`;
		document.head.append(style);
	}, factor);
}

/** A larger default font size in the browser's settings: what's in rem grows, spacing above all. */
export async function enlargeRoot(page: Page, factor: number): Promise<void> {
	await page.evaluate((by) => {
		document.documentElement.style.fontSize = `${by * 100}%`;
	}, factor);
}
