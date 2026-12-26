import AxeBuilder from '@axe-core/playwright';
import { expect, type Page } from '@playwright/test';

// @axe-core/playwright resolves its own copy of playwright-core, so its Page type is nominally
// different from ours; the objects are the same at runtime.
type AxePage = ConstructorParameters<typeof AxeBuilder>[0]['page'];

/** WCAG 2.2 AA, cumulative: axe tags A and AA of 2.0, 2.1 and 2.2. */
export const WCAG_22_AA = ['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'];

export interface A11yOptions {
	/** Limit the scan to these selectors. */
	include?: string[];
	/** Skip these selectors (use sparingly, with a comment saying why). */
	exclude?: string[];
	/** Rule ids to turn off (use sparingly, with a comment saying why). */
	disableRules?: string[];
	tags?: string[];
}

/**
 * Waits until nothing on the page is still fading or moving, so axe reads the colours a person reads
 * and not a half-transparent dialog, and a test measures where a thing ends up. What never ends (a
 * spinner) or follows the scroll is left out. An animation that doesn't end in time fails here by its
 * name, and the test goes no further.
 */
export async function animationsEnded(page: Page, timeout = 10_000) {
	const running = () =>
		page.evaluate(() => {
			// Svelte's own transitions (`in:`, the drawer's) start with a placeholder of no length,
			// and start the real one a moment later: that one is still to come.
			const about = (a: Animation) =>
				a.playState === 'finished' &&
				!(a instanceof CSSAnimation || a instanceof CSSTransition) &&
				a.effect?.getComputedTiming().endTime === 0;
			return document
				.getAnimations()
				.filter(
					(a) =>
						a.timeline === document.timeline &&
						(a.playState === 'running'
							? a.effect?.getComputedTiming().endTime !== Infinity
							: about(a))
				)
				.map((a) => {
					const name =
						a instanceof CSSAnimation
							? a.animationName
							: a instanceof CSSTransition
								? `transition of ${a.transitionProperty}`
								: a.id || 'an animation without a name';
					const el = a.effect instanceof KeyframeEffect ? a.effect.target : null;
					return `${name} on <${el?.tagName.toLowerCase() ?? '?'} class="${el?.getAttribute('class') ?? ''}">`;
				});
		});
	await expect.poll(running, { timeout, intervals: [50], message: 'still moving' }).toEqual([]);
}

/** Fails with each violation's rule, impact, targets and help URL, once the page stands still. */
export async function expectNoA11yViolations(page: Page, opts: A11yOptions = {}) {
	await animationsEnded(page);
	let axe = new AxeBuilder({ page: page as unknown as AxePage }).withTags(opts.tags ?? WCAG_22_AA);
	for (const s of opts.include ?? []) axe = axe.include(s);
	for (const s of opts.exclude ?? []) axe = axe.exclude(s);
	if (opts.disableRules?.length) axe = axe.disableRules(opts.disableRules);
	const { violations } = await axe.analyze();
	if (!violations.length) return;
	const lines = violations.flatMap((v) => [
		`${v.id} (${v.impact ?? 'n/a'}): ${v.help}`,
		`  ${v.helpUrl}`,
		...v.nodes.map((n) => `  target: ${n.target.join(' ')}`)
	]);
	throw new Error(`${violations.length} axe violation(s) on ${page.url()}:\n${lines.join('\n')}`);
}
