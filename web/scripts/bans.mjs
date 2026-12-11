// Shared logic for the lint bans (§10.18: never hard-code colours; tokens only; §10.2 spacing ramp).
// Used by scripts/check-bans.mjs and by the ESLint config.

/** Hex colour literal such as #fff, #9381B6 or #9381B6cc (not part of a word or an entity). */
export const HEX_COLOUR =
	/(?<![\w&])#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{4}|[0-9a-fA-F]{3})\b/;

/** Tailwind arbitrary value: `w-[13px]`, `bg-[#fff]`, `!mt-[2px]`, `[mask-type:alpha]`. */
export const ARBITRARY_VALUE =
	/(?:^|[\s"'`:!])-?[a-z][a-z0-9-]*-\[[^\]\s]+\]|(?:^|[\s"'`:!])\[[a-z-]+:[^\]\s]+\]/;

/**
 * A `text-*` size class outside the §8 scale (`caption`, `small`, `body`, `body-lg`, `title`,
 * `display`): Tailwind's default steps are reset (`--text-*: initial`), so `text-h2` or `text-lg`
 * compiles to nothing and the text silently renders unstyled (M5 review B4/P11). Colours
 * (`text-muted-text`), alignment and wrapping utilities are not sizes and stay allowed.
 */
export const OFF_SCALE_TEXT =
	/(?:^|[\s"'`:!(])text-(?:xs|sm|base|lg|xl|[2-9]xl|h[1-6]|heading|headline|subtitle|large|huge|tiny|md|medium|label)(?=$|[\s"'`)!;=/,}])/;

/**
 * A Tailwind breakpoint variant from the default screens (`sm:`, `md:`, `lg:`, `xl:`, `2xl:`): the
 * theme resets `--breakpoint-*` to the §7 ranges (`medium:` … `xxx-large:`), so these, and their
 * `max-*:`/`min-*:` forms, compile to nothing and the class silently does nothing (X-ui-guards). Only a class-like use counts: a
 * prefix that starts a class or follows another variant, glued to a utility. `{ md: 1 }`, a
 * parameter `md: string` and `cond ? sm : lg` are code, not classes, and stay allowed.
 */
export const DEAD_BREAKPOINT = /(?:^|[\s"'`!:])(?:(?:max|min)-)?(?:2xl|xl|lg|md|sm):(?=[a-z!-])/;

/**
 * A Phosphor import without a weight (§10.2 icons: Phosphor Bold, Fill only for selected or on
 * states). `~icons/ph/gear` is the Regular weight, which the design doesn't use (X-ui-guards). It
 * matches a source line (`'~icons/ph/gear'`) and a bare import string, which is what eslint sees.
 */
export const UNWEIGHTED_ICON = /~icons\/ph\/[a-z0-9-]+?(?<!-bold|-fill)(?=$|['"`?])/;

/**
 * Spacing steps allowed in utilities (design-tokens.md §5): the §10.2 ramp as Tailwind steps,
 * where step n is n x 4px. Anything else (`p-11`, `gap-15`, `m-3.5`, `w-64`) is off the ramp.
 * Fixed sizes are not steps: they are named layout tokens from design-tokens.md §7, written
 * with Tailwind's variable shorthand (`w-(--rail-width)`, `max-w-(--manuscript-width)`) or as
 * `var(--rail-width)` in a style binding. Keywords (`w-full`, `h-px`) and fractions (`w-1/2`)
 * are not steps either and stay allowed.
 */
export const ALLOWED_STEPS = new Set([
	'0',
	'0.5',
	'1',
	'1.5',
	'2',
	'2.5',
	'3',
	'4',
	'5',
	'6',
	'7',
	'8',
	'9',
	'10',
	'12',
	'13',
	'14'
]);

/** Utilities that take a numeric spacing step. Keywords (`w-full`, `h-px`, `gap-x-px`) and fractions (`w-1/2`) are not steps. */
const SIDES = '[xytrblse]?';
const SPACING_PREFIX = `(?:[pm]${SIDES}|gap(?:-[xy])?|space-[xy]|inset(?:-[xy])?|top|right|bottom|left|start|end|size|(?:min-|max-)?[wh]|basis|translate-[xy]|scroll-[pm]${SIDES})`;
const SPACING_UTILITY = new RegExp(
	`(?:^|[\\s"'\`:!(])-?${SPACING_PREFIX}-(\\d+(?:\\.\\d+)?)(?=$|[\\s"'\`)!])`,
	'g'
);

/** Numeric spacing steps in `text` that are not on the ramp, e.g. ['11'] for `p-11`. */
export function offRampSteps(text) {
	return [...text.matchAll(SPACING_UTILITY)].map((m) => m[1]).filter((n) => !ALLOWED_STEPS.has(n));
}

export const hasOffRampStep = (text) => offRampSteps(text).length > 0;

/**
 * Control heights (§10.2, design-tokens.md §6, review I23 and 02 §4a): a control is 40 px
 * (`--control-height`) or 32 px dense (`--control-height-dense`), and grows to `--target-min` under
 * a coarse pointer. Three ways a stray height gets in, each refused:
 *  - a daisyUI size other than the two (`btn-xs`, `btn-lg`, `input-xl`, `select-xs`, …); daisyUI's
 *    md is 40 px and its sm 32 px;
 *  - a height utility on a daisyUI control class (`btn h-7`, `btn min-h-12`, `btn size-6`);
 *  - a height declaration in a control's CSS rule (`.fr-preset { min-height: calc(var(--spacing) * 7) }`),
 *    where a control is a `button`, `select`, `input` or `summary`, a button-like `role`, or a class
 *    named for one (`*button`, `*btn`, `*preset`, `*-action`).
 * A height written with the tokens is fine; so are `auto`, `0`, `100%`, `1px` (visually hidden)
 * and a feature's own variable, which is the height decided where it is set.
 */
export const CONTROL_SIZE =
	/(?:^|[\s"'`:!])(?:btn|input|select|file-input)-(?:xs|lg|xl)(?=$|[\s"'`)!])/;

/** A daisyUI control class (button or one-line field) in a class string. */
const CONTROL_CLASS = /(?:^|[\s"'`:!])(?:btn|input|select|file-input)(?=$|[\s"'`)!])/;

/** A height utility: `h-7`, `min-h-12`, `size-6`, `h-(--row-height-compact)`; keywords excepted. */
const HEIGHT_UTILITY =
	/(?:^|[\s"'`:!])(?:(?:min-)?h|size)-(\d+(?:\.\d+)?|\(--[\w-]+\))(?=$|[\s"'`)!])/g;

/** The heights a control may name: the two control tokens, the coarse target and the query bar. */
const CONTROL_TOKENS = /^--(?:control-height(?:-dense)?|target-min|query-bar-height)$/;

/**
 * Height utilities on a daisyUI control in `text`, one class value (a string literal's value), that
 * aren't one of the control tokens.
 */
export function controlHeightUtilities(text) {
	if (!CONTROL_CLASS.test(text)) return [];
	return [...text.matchAll(HEIGHT_UTILITY)]
		.filter((m) => !(m[1].startsWith('(') && CONTROL_TOKENS.test(m[1].slice(1, -1))))
		.map((m) => m[0].trim());
}

/**
 * The same check over a source line: only within one quoted value (or one `@apply`), so a control
 * class and a height on different elements of the line (`<div class="h-8"><button class="btn">`),
 * or a bare word (`Type your input here`), are not read as one class list.
 */
export const controlHeightInLine = (line) =>
	[...line.matchAll(/"([^"]*)"|'([^']*)'|`([^`]*)`|@apply\s([^;]*)/g)].some(
		(m) => controlHeightUtilities(m[1] ?? m[2] ?? m[3] ?? m[4]).length > 0
	);

/** A compound selector naming a control (the subject of a rule, its last compound). */
const CONTROL_COMPOUND =
	/^(?:button|select|input|summary)(?![\w-])|\[role=["']?(?:button|tab|radio|switch|menuitem\w*|option)["']?\]|\.[\w-]*(?:button|btn|preset)(?![\w-])|\.[\w-]+-action(?![\w-])/;

/** True when one selector of the list `selectors` has a control as its subject. */
export const isControlSelector = (selectors) =>
	selectors.split(',').some((s) =>
		CONTROL_COMPOUND.test(
			s
				.trim()
				.split(/\s*[>+~]\s*|\s+/)
				.pop()
		)
	);

const HEIGHT_PROPERTY = /^(?:min-)?(?:height|block-size)$/;

/** True when a CSS height value isn't a control token or a keyword (see CONTROL_SIZE). */
export function offTokenHeight(value) {
	const v = value.replace(/\s*!important\s*$/, '').trim();
	if (
		/^(?:auto|0|100%|1px|none|inherit|initial|unset|fit-content|min-content|max-content)$/.test(v)
	)
		return false;
	const names = [...v.matchAll(/var\(\s*(--[\w-]+)/g)].map((m) => m[1]);
	// A feature's own variable (`--tb-rail-h`) is the height chosen where it is set; a design token
	// other than the control tokens (`--spacing`, `--row-height-compact`, `--icon-size-row`) is not
	// a control height.
	const tokens = names.filter((n) => CONTROL_TOKENS.test(n));
	const design = names.filter(
		(n) => !CONTROL_TOKENS.test(n) && /^--(?:spacing|row-height|icon-size|art-height|text-)/.test(n)
	);
	if (design.length) return true;
	if (/\d(?:px|r?em|ch|vh|svh|dvh|lh|%)/.test(v.replace(/var\([^)]*\)/g, ''))) return true;
	return tokens.length === 0 && names.length === 0;
}

/**
 * Lines of `css` (a stylesheet, or a Svelte file whose `<style>` blocks are scanned) where a
 * control's rule declares a height other than the control tokens. Nested rules and at-rules are
 * followed; the innermost selector decides.
 */
export function controlHeightLines(source, isSvelte = false) {
	const text = stripComments(source);
	const ranges = isSvelte
		? [...text.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)].map((m) => [
				m.index + m[0].indexOf('>') + 1,
				m.index + m[0].indexOf('>') + 1 + m[1].length
			])
		: [[0, text.length]];
	const lines = [];
	for (const [start, end] of ranges) {
		const stack = [];
		let prelude = '';
		let at = start;
		// A declaration ends at `;`, or at the rule's `}` when it is the last one and has none.
		const declaration = () => {
			const decl = /^\s*([\w-]+)\s*:\s*([\s\S]*)$/.exec(prelude);
			// The innermost rule's selector, with a nested `&` replaced by its parent's.
			let selector = '';
			for (const s of stack) {
				if (!s || s.startsWith('@')) continue;
				selector = s.includes('&') && selector ? s.replaceAll('&', selector) : s;
			}
			if (
				decl &&
				selector &&
				HEIGHT_PROPERTY.test(decl[1]) &&
				isControlSelector(selector) &&
				offTokenHeight(decl[2])
			) {
				const offset = at + prelude.search(/\S/);
				lines.push(text.slice(0, offset).split('\n').length);
			}
		};
		for (let i = start; i < end; i++) {
			const c = text[i];
			if (c === '{') {
				stack.push(prelude.trim());
				prelude = '';
				at = i + 1;
			} else if (c === '}') {
				declaration();
				stack.pop();
				prelude = '';
				at = i + 1;
			} else if (c === ';') {
				declaration();
				prelude = '';
				at = i + 1;
			} else prelude += c;
		}
	}
	return lines;
}

/** Attributes whose values are fragments or identifiers, never colours (`href="#add"`). */
export const FRAGMENT_ATTRIBUTES = /^(?:href|xlink:href|id|for|name|popovertarget|aria-[a-z]+)$/;

/** Paths exempt from the bans (posix, relative to web/). */
export const EXEMPT = [/^src\/lib\/theme\//, /^src\/lib\/api\/schema\.d\.ts$/, /\.generated\./];

export const isExempt = (file) => EXEMPT.some((re) => re.test(file));

/** Blank out comments, keeping line breaks so reported line numbers stay right. */
export function stripComments(source) {
	const blank = (m) => m.replace(/[^\n]/g, ' ');
	return source
		.replace(/<!--[\s\S]*?-->/g, blank)
		.replace(/\/\*[\s\S]*?\*\//g, blank)
		.replace(/(^|[^:\w"'`])\/\/[^\n]*/g, (m, lead) => lead + blank(m.slice(lead.length)));
}

/** Remove `href="#x"`-style attribute values, which look like hex colours but aren't. */
function stripFragmentValues(line) {
	return line.replace(/([\w:-]+)\s*=\s*(?:"[^"]*"|'[^']*')/g, (m, name) =>
		FRAGMENT_ATTRIBUTES.test(name) ? ' '.repeat(m.length) : m
	);
}

/**
 * `file` (a path) says how to read `source`: a `.css` file is all CSS; a `.svelte` file (or any
 * source with a `<style>` block) has its style blocks read as CSS for the control-height rule.
 * @returns {{ line: number, kind: 'hex' | 'arbitrary' | 'spacing' | 'text' | 'breakpoint' | 'icon' | 'height' }[]}
 */
export function findViolations(source, file = '') {
	const found = [];
	stripComments(source)
		.split('\n')
		.forEach((line, i) => {
			if (HEX_COLOUR.test(stripFragmentValues(line))) found.push({ line: i + 1, kind: 'hex' });
			if (ARBITRARY_VALUE.test(line)) found.push({ line: i + 1, kind: 'arbitrary' });
			if (hasOffRampStep(line)) found.push({ line: i + 1, kind: 'spacing' });
			if (OFF_SCALE_TEXT.test(line)) found.push({ line: i + 1, kind: 'text' });
			if (DEAD_BREAKPOINT.test(line)) found.push({ line: i + 1, kind: 'breakpoint' });
			if (UNWEIGHTED_ICON.test(line)) found.push({ line: i + 1, kind: 'icon' });
			if (CONTROL_SIZE.test(line) || controlHeightInLine(line))
				found.push({ line: i + 1, kind: 'height' });
		});
	const css = file.endsWith('.css');
	if (css || file.endsWith('.svelte') || /<style[\s>]/.test(source)) {
		for (const line of new Set(controlHeightLines(source, !css)))
			if (!found.some((f) => f.line === line && f.kind === 'height'))
				found.push({ line, kind: 'height' });
	}
	return found.sort((a, b) => a.line - b.line);
}

// §10.18: no hex colours and no Tailwind arbitrary values outside the theme module; §10.2:
// spacing utilities only on the ramp (design-tokens.md §5); no dead breakpoint variants and no
// unweighted Phosphor icons (X-ui-guards); control heights only from the two tokens (X-ctl-geometry).
// The eslint rule (`lodestar/no-banned-literals` in eslint.config.js), here beside its patterns so
// bans.test.ts can run it; scripts/check-bans.mjs uses the same patterns.
export const noBannedLiterals = {
	meta: { type: 'problem', schema: [] },
	create(context) {
		function check(node, text, attribute) {
			if (!(attribute && FRAGMENT_ATTRIBUTES.test(attribute)) && HEX_COLOUR.test(text)) {
				context.report({ node, message: 'Hex colour literal: use a theme token.' });
			}
			if (ARBITRARY_VALUE.test(text)) {
				context.report({
					node,
					message: 'Tailwind arbitrary value: use a token or scale value.'
				});
			}
			if (DEAD_BREAKPOINT.test(text)) {
				context.report({
					node,
					message:
						'sm:/md:/lg:/xl:/2xl: compile to nothing here: use medium:, large:, x-large:, xx-large: or xxx-large:.'
				});
			}
			if (UNWEIGHTED_ICON.test(text)) {
				context.report({
					node,
					message:
						'Phosphor icon without a weight: import the -bold glyph (-fill only for selected or on states).'
				});
			}
			if (CONTROL_SIZE.test(text) || controlHeightUtilities(text).length) {
				context.report({
					node,
					message:
						'Control height outside the two tokens: use the default (40 px) or dense (32 px) control, or h-(--control-height) / h-(--control-height-dense).'
				});
			}
			const steps = offRampSteps(text);
			if (steps.length) {
				context.report({
					node,
					message: `Spacing step ${steps.join(', ')} is off the ramp: use 0, 0.5, 1, 1.5, 2, 2.5, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13 or 14 (fixed sizes are layout tokens).`
				});
			}
		}
		return {
			Literal: (node) => typeof node.value === 'string' && check(node, node.value),
			TemplateElement: (node) => check(node, node.value.raw),
			SvelteLiteral: (node) => check(node, node.value, node.parent?.key?.name)
		};
	}
};
