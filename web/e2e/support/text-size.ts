// The two ways a reader makes text larger. The type scale is in px (tokens.css §8), so they differ.
import type { Page } from '@playwright/test';

/** A browser's text-only zoom: every `--text-*` size and its line height, `factor` times as large. */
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

/** A larger default font size in the browser's settings: what's in rem grows, spacing above all. */
export async function enlargeRoot(page: Page, factor: number): Promise<void> {
	await page.evaluate((by) => {
		document.documentElement.style.fontSize = `${by * 100}%`;
	}, factor);
}
