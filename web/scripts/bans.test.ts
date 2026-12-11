// @vitest-environment node
import { RuleTester } from 'eslint';
import { describe, expect, it } from 'vitest';
import {
	DEAD_BREAKPOINT,
	UNWEIGHTED_ICON,
	controlHeightLines,
	findViolations,
	isControlSelector,
	isExempt,
	noBannedLiterals,
	offTokenHeight,
	stripComments
} from './bans.mjs';

const kinds = (src: string) => findViolations(src).map((v) => v.kind);

describe('lint bans', () => {
	it('flags hex colours', () => {
		expect(kinds('<div style="color: #9381B6">')).toEqual(['hex']);
		expect(kinds("const c = '#abc';")).toEqual(['hex']);
		expect(kinds('fill: #11223344;')).toEqual(['hex']);
	});

	it('flags Tailwind arbitrary values, including important and variant prefixes', () => {
		expect(kinds('<div class="w-[13px]">')).toEqual(['arbitrary']);
		expect(kinds('<div class="!mt-[2px]">')).toEqual(['arbitrary']);
		expect(kinds('<div class="medium:hover:-top-[3px]">')).toEqual(['arbitrary']);
		expect(kinds('<div class="[mask-type:alpha]">')).toEqual(['arbitrary']);
	});

	it('flags arbitrary hex colours as both', () => {
		expect(kinds('<div class="bg-[#fff]">').sort()).toEqual(['arbitrary', 'hex']);
	});

	it('ignores issue references in comments', () => {
		expect(kinds('// issue #123')).toEqual([]);
		expect(kinds('const x = 1; // see #123')).toEqual([]);
		expect(kinds('/* fix #abc */')).toEqual([]);
		expect(kinds('<!-- bg-[#fff] -->')).toEqual([]);
	});

	it('keeps line numbers when stripping comments', () => {
		const src = '/* a\nb */\nconst c = "#fff";';
		expect(stripComments(src).split('\n')).toHaveLength(3);
		expect(findViolations(src)).toEqual([{ line: 3, kind: 'hex' }]);
	});

	it('ignores URL fragments and ids that look like hex', () => {
		expect(kinds('<a href="#add">Add</a>')).toEqual([]);
		expect(kinds('<label for="bad">')).toEqual([]);
		expect(kinds('<div id="fee" aria-describedby="#abc">')).toEqual([]);
		expect(kinds('<a href="#add" style="color: #fff">')).toEqual(['hex']);
	});

	it('does not flag plain class names or https URLs', () => {
		expect(kinds('<div class="w-4 medium:p-2 hover:bg-primary">')).toEqual([]);
		expect(kinds("const u = 'https://example.com/a';")).toEqual([]);
	});

	it('rejects spacing steps that are off the ramp', () => {
		expect(kinds('<div class="p-11">')).toEqual(['spacing']);
		expect(kinds('<div class="medium:-mt-15 gap-x-16">')).toEqual(['spacing']);
		expect(kinds('<div class="m-3.5 w-64 h-96">')).toEqual(['spacing']);
		expect(kinds("const c = cond ? 'space-y-11' : 'top-20';")).toEqual(['spacing']);
		expect(kinds('<div class="!inset-x-15 size-11">')).toEqual(['spacing']);
	});

	it('rejects text size classes outside the type scale', () => {
		expect(kinds('<h1 class="text-h2 font-semibold">')).toEqual(['text']);
		expect(kinds('<p class="medium:text-lg">')).toEqual(['text']);
		expect(kinds('<span class="text-label font-semibold">')).toEqual(['text']);
		expect(kinds('<span class="text-small">')).toEqual([]);
		expect(kinds("const c = cond ? 'text-xs' : 'text-2xl';")).toEqual(['text']);
		expect(kinds('@apply font-semibold text-lg;')).toEqual(['text']);
		expect(kinds('<p class:text-xl={big}>')).toEqual(['text']);
		expect(kinds('<p class="text-sm/6">')).toEqual(['text']);
	});

	it('accepts the type scale, colours, alignment and wrapping', () => {
		for (const c of [
			'text-caption',
			'text-small',
			'text-body',
			'text-body-lg',
			'text-title',
			'text-display',
			'text-muted-text',
			'text-base-content',
			'text-error',
			'text-start',
			'text-end',
			'text-center',
			'text-balance',
			'text-ellipsis'
		])
			expect(kinds(`<p class="${c}">`)).toEqual([]);
	});

	it('accepts every step on the ramp', () => {
		expect(kinds('<div class="p-12">')).toEqual([]);
		expect(kinds('<div class="gap-0.5">')).toEqual([]);
		for (const n of [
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
		]) {
			expect(kinds(`<div class="px-${n} -mt-${n} medium:gap-y-${n} h-${n}">`)).toEqual([]);
		}
	});

	it('leaves keywords, fractions, layout tokens and other utilities alone', () => {
		expect(
			kinds('<div class="w-full h-px w-1/2 top-1/2 max-w-(--manuscript-width) w-(--rail-width)">')
		).toEqual([]);
		expect(
			kinds(
				'<div class="bg-primary/50 text-body leading-5 z-50 opacity-95 duration-150 grid-cols-12 line-clamp-3">'
			)
		).toEqual([]);
		expect(kinds('<div class="p-1.55">')).toEqual(['spacing']);
	});

	it('reports ban kinds independently', () => {
		expect(kinds('<div class="p-11 w-[13px]">').sort()).toEqual(['arbitrary', 'spacing']);
	});

	it('flags the default breakpoint variants the theme removed', () => {
		for (const v of ['sm', 'md', 'lg', 'xl', '2xl'])
			expect(kinds(`<div class="grid ${v}:grid-cols-2">`)).toEqual(['breakpoint']);
		expect(kinds('<div class="p-4 xl:p-6">')).toEqual(['breakpoint']);
		expect(kinds('<div class="hover:md:underline">')).toEqual(['breakpoint']);
		expect(kinds('<div class="md:!p-2">')).toEqual(['breakpoint']);
		expect(kinds("const c = wide ? 'lg:flex' : 'block';")).toEqual(['breakpoint']);
		expect(kinds('<div class={`gap-2 sm:gap-4`}>')).toEqual(['breakpoint']);
	});

	it('accepts the theme breakpoints and code that only looks like a variant', () => {
		for (const v of ['medium', 'large', 'x-large', 'xx-large', 'xxx-large'])
			expect(kinds(`<div class="${v}:grid-cols-2">`)).toEqual([]);
		expect(kinds('const sizes = { sm: 1, md: 2, lg: 3 };')).toEqual([]);
		expect(kinds('const s = {sm:1,md:2};')).toEqual([]);
		expect(kinds('function pad(md: string, lg?: number) {}')).toEqual([]);
		expect(kinds('const w = wide ? lg : sm;')).toEqual([]);
		expect(kinds("const label = 'Size: md';")).toEqual([]);
		expect(kinds('// sm:grid-cols-2 in a comment')).toEqual([]);
	});

	it('flags Phosphor imports without a weight', () => {
		expect(kinds("import IconGear from '~icons/ph/gear';")).toEqual(['icon']);
		expect(kinds('import IconX from "~icons/ph/x-circle";')).toEqual(['icon']);
		expect(kinds("export { default as bell } from '~icons/ph/bell';")).toEqual(['icon']);
		expect(kinds("const load = () => import('~icons/ph/warning');")).toEqual(['icon']);
		expect(kinds("import IconThin from '~icons/ph/gear-thin';")).toEqual(['icon']);
		expect(kinds("import IconLight from '~icons/ph/gear-light';")).toEqual(['icon']);
		expect(kinds("import IconDuo from '~icons/ph/gear-duotone';")).toEqual(['icon']);
	});

	it('accepts Bold and Fill Phosphor imports', () => {
		expect(kinds("import IconGear from '~icons/ph/gear-bold';")).toEqual([]);
		expect(kinds("import IconStar from '~icons/ph/star-fill';")).toEqual([]);
		expect(kinds("import IconDots from '~icons/ph/dots-three-circle-bold';")).toEqual([]);
		expect(kinds("import IconRaw from '~icons/ph/gear-bold?raw';")).toEqual([]);
	});

	it('flags the max-/min- forms of the removed breakpoints', () => {
		for (const v of ['max-sm', 'max-md', 'min-lg', 'max-xl', 'min-2xl'])
			expect(kinds(`<div class="${v}:hidden">`)).toEqual(['breakpoint']);
		expect(kinds('<div class="max-medium:hidden min-large:flex">')).toEqual([]);
		expect(kinds('<div class="max-w-full min-h-0">')).toEqual([]);
	});

	it('matches a bare import string, as eslint passes it, without quotes', () => {
		expect(UNWEIGHTED_ICON.test('~icons/ph/gear')).toBe(true);
		expect(UNWEIGHTED_ICON.test('~icons/ph/gear-bold')).toBe(false);
		expect(UNWEIGHTED_ICON.test('~icons/ph/star-fill')).toBe(false);
		expect(UNWEIGHTED_ICON.test('~icons/ph/gear-bold?raw')).toBe(false);
		expect(DEAD_BREAKPOINT.test('sm:grid-cols-2')).toBe(true);
	});

	it('refuses daisyUI control sizes other than the two heights (I23, 02 §4a)', () => {
		for (const c of ['btn-xs', 'btn-lg', 'btn-xl', 'input-xs', 'input-lg', 'select-xl'])
			expect(kinds(`<button class="btn ${c}">`)).toEqual(['height']);
		expect(kinds("const size = dense ? 'btn-sm' : 'btn-lg';")).toEqual(['height']);
		expect(kinds('<input class="file-input file-input-xs">')).toEqual(['height']);
	});

	it('refuses a height utility on a daisyUI control', () => {
		expect(kinds('<button class="btn h-7">')).toEqual(['height']);
		expect(kinds('<button class="btn btn-ghost min-h-6 px-2">')).toEqual(['height']);
		expect(kinds('<button class="btn btn-square size-6">')).toEqual(['height']);
		expect(kinds('<select class="select h-(--row-height-compact)">')).toEqual(['height']);
		// 32 px is right, but only through the token or `btn-sm`.
		expect(kinds('<button class="btn h-8">')).toEqual(['height']);
	});

	it('accepts the two control sizes and the control tokens', () => {
		expect(kinds('<button class="btn btn-sm btn-primary">')).toEqual([]);
		expect(kinds('<input class="input input-sm w-full">')).toEqual([]);
		expect(kinds('<select class="select select-md">')).toEqual([]);
		expect(kinds('<a class="btn min-h-(--control-height-dense)">')).toEqual([]);
		expect(
			kinds('<a class="btn h-(--control-height) pointer-coarse:min-h-(--target-min)">')
		).toEqual([]);
		// Not controls: a height on anything else, an icon in a row, a word that isn't a class.
		expect(kinds('<div class="h-7 min-h-12">')).toEqual([]);
		expect(kinds('<IconX class="size-4" />')).toEqual([]);
		expect(kinds("const label = 'Select a size: lg';")).toEqual([]);
		expect(kinds('<div class="btn-group h-full">')).toEqual([]);
	});

	it('reads a height utility only in the same class value as the control class', () => {
		// A control and a height on different elements of one line, or a word that isn't a class.
		expect(kinds('<button class="btn btn-ghost"><IconX class="size-4" /></button>')).toEqual([]);
		expect(kinds('<div class="h-8"><button class="btn">')).toEqual([]);
		expect(kinds('<p class="h-6">Type your input here</p>')).toEqual([]);
		expect(kinds("const cls = kind === 'input' ? 'h-8' : 'h-6';")).toEqual([]);
		expect(kinds('<span class="h-7">Select</span> <a class="btn">x</a>')).toEqual([]);
		// The height in the control's own class value is still refused, beside a clean element.
		expect(kinds('<div class="h-8"><button class="btn btn-ghost h-7">')).toEqual(['height']);
		expect(kinds("const cls = dense ? 'btn size-6' : 'btn';")).toEqual(['height']);
		expect(kinds('<input class="input {wide} h-9" />')).toEqual(['height']);
		expect(kinds('.x { @apply btn h-7; }')).toEqual(['height']);
	});

	it('refuses a control rule in CSS whose height is not a control token', () => {
		const css = [
			'.fr-icon-button {',
			'\twidth: calc(var(--spacing) * 6);',
			'\theight: calc(var(--spacing) * 6);',
			'}',
			'.fr-preset { min-height: 28px; }',
			'.ls-raw button { min-block-size: var(--row-height-compact); }',
			".x [role='tab'] { block-size: 2.5rem; }",
			'.rr-action {',
			'\tmin-height: calc(var(--spacing) * 8);',
			'}'
		].join('\n');
		expect(controlHeightLines(css)).toEqual([3, 5, 6, 7, 9]);
		expect(findViolations(css, 'a.css').map((v) => v.line)).toEqual([3, 5, 6, 7, 9]);
	});

	it('follows nesting and at-rules to the rule that holds the height', () => {
		const css = [
			'@media (pointer: coarse) {',
			'\t.tb-sort {',
			'\t\t& .tb-button { height: calc(var(--spacing) * 9); }',
			'\t\t.tb-icon { height: var(--icon-size-row); }',
			'\t}',
			'\tbutton:hover { min-height: 36px; }',
			'}'
		].join('\n');
		expect(controlHeightLines(css)).toEqual([3, 6]);
	});

	it('reads the last declaration of a rule when it has no semicolon', () => {
		const css = [
			'.a-button { color: red; min-height: 28px }',
			'.b-preset {',
			'\theight: calc(var(--spacing) * 7)',
			'}',
			'.c-button { min-height: var(--control-height-dense) }'
		].join('\n');
		expect(controlHeightLines(css)).toEqual([1, 3]);
	});

	it('accepts the control tokens, keywords and non-controls in CSS', () => {
		const css = [
			'.a-button { min-height: var(--control-height-dense); }',
			'.b-button { height: var(--control-height); }',
			'@media (pointer: coarse) { .c-preset { min-height: var(--target-min); } }',
			'.query input { height: var(--query-bar-height); }',
			'.d-button { height: auto; min-height: 0; }',
			'.sr button { height: 1px; }',
			'.e-btn { min-block-size: var(--tb-rail-h, var(--control-height-dense)); }',
			'.rr-action .rr-icon { height: var(--icon-size-row); }',
			'.rr-actions { height: 100%; }',
			'.fr-presets { min-height: calc(var(--spacing) * 7); }',
			'.row { height: var(--row-height-compact); }',
			'.fr-icon-button { width: calc(var(--spacing) * 6); }'
		].join('\n');
		expect(controlHeightLines(css)).toEqual([]);
	});

	it('reads only the style blocks of a Svelte file as CSS', () => {
		const svelte = [
			'<script>const x = { height: 5 }; button;</script>',
			'<button class="ok">{#if a}b{/if}</button>',
			'<style>',
			'\t.my-button { min-height: calc(var(--spacing) * 6); }',
			'</style>'
		].join('\n');
		expect(controlHeightLines(svelte, true)).toEqual([4]);
		expect(findViolations(svelte, 'X.svelte')).toEqual([{ line: 4, kind: 'height' }]);
		// A .ts file is never read as CSS.
		expect(findViolations('const s = { button: 1 }; .x-button { height: 3px; }', 'a.ts')).toEqual(
			[]
		);
	});

	it('names a control by its selector subject, not its ancestors', () => {
		expect(isControlSelector('.fr-preset')).toBe(true);
		expect(isControlSelector('.ls-detail-raw button')).toBe(true);
		expect(isControlSelector('a.btn:hover')).toBe(true);
		expect(isControlSelector(".x > [role='radio']")).toBe(true);
		expect(isControlSelector('.row, .fr-icon-button:hover')).toBe(true);
		expect(isControlSelector('.rr-action .rr-icon')).toBe(false);
		expect(isControlSelector('button > span')).toBe(false);
		expect(isControlSelector('.rr-actions')).toBe(false);
		expect(isControlSelector('.fr-presets')).toBe(false);
	});

	it('tells control-token heights from the rest', () => {
		for (const v of [
			'var(--control-height)',
			'var(--control-height-dense)',
			'var(--target-min)',
			'var(--query-bar-height)',
			'var(--control-height-dense) !important',
			'auto',
			'100%',
			'var(--x-h)'
		])
			expect(offTokenHeight(v), v).toBe(false);
		for (const v of [
			'calc(var(--spacing) * 8)',
			'28px',
			'2rem',
			'var(--row-height-compact)',
			'var(--icon-size-row)',
			'calc(var(--control-height) + 4px)'
		])
			expect(offTokenHeight(v), v).toBe(true);
	});

	it('exempts the theme module and generated files', () => {
		expect(isExempt('src/lib/theme/riverstone.ts')).toBe(true);
		expect(isExempt('src/lib/api/schema.d.ts')).toBe(true);
		expect(isExempt('src/lib/ui/Button.svelte')).toBe(false);
	});
});

// The eslint half: the same rule `eslint.config.js` registers, run the way eslint runs it.
RuleTester.describe = describe;
RuleTester.it = it;
RuleTester.itOnly = it.only;
const tester = new RuleTester({ languageOptions: { ecmaVersion: 'latest', sourceType: 'module' } });
const reports = (message: RegExp) => [{ message }];

tester.run('no-banned-literals', noBannedLiterals, {
	valid: [
		"import IconGear from '~icons/ph/gear-bold';",
		"import IconStar from '~icons/ph/star-fill';",
		"const c = 'grid medium:grid-cols-2';",
		'const sizes = { sm: 1, md: 2 };',
		"const c = 'btn btn-sm min-h-(--control-height-dense)';"
	],
	invalid: [
		{
			code: "import IconGear from '~icons/ph/gear';",
			errors: reports(/Phosphor icon without a weight/)
		},
		{
			code: "const load = () => import('~icons/ph/warning');",
			errors: reports(/Phosphor icon without a weight/)
		},
		{
			code: "const c = 'grid sm:grid-cols-2';",
			errors: reports(/compile to nothing here/)
		},
		{ code: 'const c = `p-4 max-md:p-2`;', errors: reports(/compile to nothing here/) },
		{ code: "const c = 'btn btn-xs';", errors: reports(/Control height outside the two tokens/) },
		{ code: 'const c = `btn h-7 ${x}`;', errors: reports(/Control height outside the two tokens/) }
	]
});
