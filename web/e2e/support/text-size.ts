import type { Page } from '@playwright/test';

/** Text at `n` times its size, and the reader's own line height: the tokens every line is set in. */
export const enlarge = (page: Page, n: number) =>
	page.addInitScript((n) => {
		const sizes = { caption: [12, 16], small: [13, 18], body: [14, 20], 'body-lg': [16, 24] };
		const css = Object.entries(sizes).map(
			([k, [size, line]]) =>
				`--text-${k}:${size! * n}px!important;--text-${k}--line-height:${line! * n}px!important`
		);
		const add = () => {
			const style = document.createElement('style');
			style.textContent = `:root{${css.join(';')}}`;
			document.documentElement.append(style);
		};
		if (document.documentElement) add();
		else document.addEventListener('readystatechange', add, { once: true });
	}, n);
