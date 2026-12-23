// Larger text, as a browser's text-only zoom draws it. The type scale is in px (tokens.css §8), so a
// larger root font size would grow the spacing and leave the letters as they are: scale every
// `--text-*` size and its line height instead.
import type { Page } from '@playwright/test';

export async function enlargeText(page: Page, factor: number): Promise<void> {
	await page.evaluate((by) => {
		const root = document.documentElement;
		const now = getComputedStyle(root);
		const steps = ['caption', 'small', 'body', 'body-lg', 'title', 'display'];
		for (const name of steps.flatMap((s) => [`--text-${s}`, `--text-${s}--line-height`])) {
			const px = parseFloat(now.getPropertyValue(name));
			if (!(px > 0)) throw new Error(`${name} isn't a size: the scale in tokens.css changed`);
			root.style.setProperty(name, `${px * by}px`);
		}
	}, factor);
}
