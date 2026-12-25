// The page frame (§10.2) as class strings, used by every destination's wrapper and `h1`. They are
// strings, not components, because a compiled component costs about 0.75 kB gzipped in every
// route that uses it (X-page-frame decisions, runner call), and §10.1 caps route JS. Steps are on
// the §10.2 spacing ramp; widths and colours are tokens or Tailwind's own scale.
//
// Two widths, both centred (X-va-page-frame): `shell` (120 rem) is the top bar, Search, Discover and
// Logs; `page` (96 rem) is every other page, inside it.
import { FOCUS_RING } from '../classes';

/** The frame: the shell's width, and its gutters: 16 px, 24 px from `large`; none in print. */
export const PAGE_FRAME =
	'mx-auto flex w-full max-w-shell flex-1 flex-col px-4 py-4 large:px-6 large:py-6 print:p-0';
/** The frame's content box: the whole frame (Search, Discover, Logs). */
export const PAGE_BODY_FULL = 'flex w-full flex-1 flex-col gap-4';
/** Every other page. */
export const PAGE_BODY = `${PAGE_BODY_FULL} mx-auto max-w-page`;
/** The heading row: the `h1`, then PAGE_ACTIONS at its end. A way back goes above the row, a
 *  line on what the page is for under it. */
export const PAGE_HEADER = 'flex flex-wrap items-center justify-between gap-x-4 gap-y-2';
/** The page's actions, and its Help link last. */
export const PAGE_ACTIONS = 'flex flex-wrap items-center gap-x-4 gap-y-2';
/** The page's one `h1`; give it `tabindex="-1"` and an `id` where a page moves focus to it. */
export const PAGE_H1 = `text-display font-semibold wrap-anywhere ${FOCUS_RING}`;
