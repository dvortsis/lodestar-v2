// Safari doesn't focus a button or a checkbox that is pressed: focus goes to the nearest parent that
// can have it, <main> as a rule, or is lost. Playwright's WebKit can't show it: on Linux, WebKit does
// focus what is pressed (`HTMLFormControlElement::isMouseFocusable`). So the press is imitated here,
// in Chromium, for pages that have loaded. Not imitated: a control with a `tabindex` of its own does
// take focus in Safari.
import type { Page } from '@playwright/test';

export const pressLikeSafari = (page: Page) =>
	page.evaluate(() =>
		addEventListener(
			'mousedown',
			(event) => {
				const control = (event.target as Element).closest('button, label, input[type="checkbox"]');
				if (!control) return;
				event.preventDefault();
				const holder = control.parentElement?.closest<HTMLElement>('[tabindex]');
				if (holder)
					holder.focus({ preventScroll: true }); // a press never scrolls
				else (document.activeElement as HTMLElement | null)?.blur();
			},
			true
		)
	);
