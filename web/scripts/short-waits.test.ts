import { Linter } from 'eslint';
import { describe, expect, it } from 'vitest';
import { SHORT_WAITS } from './short-waits.mjs';

const linter = new Linter();
const problems = (code: string) =>
	linter.verify(code, {
		languageOptions: { ecmaVersion: 2024, sourceType: 'module' },
		rules: { 'no-restricted-syntax': ['error', ...SHORT_WAITS] }
	});

describe('SHORT_WAITS', () => {
	it.each([
		'waitFor(f, { timeout: 2000 });',
		'waitFor(f, { interval: 5, timeout: 9_999 });',
		'vi.waitFor(f, { timeout: 2000 });',
		'vi.waitFor(f, 2000);',
		'vi.waitUntil(f, 2000);',
		'expect.poll(f, { timeout: 2000 }).toBe(1);',
		"screen.findByRole('button', {}, { timeout: 2000 });",
		"findAllByText('x', {}, { timeout: 2000 });",
		'const WAIT = { timeout: 2000 };',
		'configure({ asyncUtilTimeout: 2000 });',
		'vi.setConfig({ testTimeout: 10_000 });',
		"it('x', f, 5000);",
		"it.only('x', f, 10_000);",
		"it.each([1])('x', f, 5000);",
		'beforeEach(f, 5000);'
	])('refuses %s', (code) => {
		const found = problems(code);
		expect(found).toHaveLength(1);
		expect(found[0]!.ruleId).toBe('no-restricted-syntax');
	});

	it.each([
		'waitFor(f);',
		'waitFor(f, { timeout: 10_000 });',
		'waitFor(f, { interval: 5 });',
		'vi.waitFor(f, 10_000);',
		"screen.findByRole('button', { level: 1 });",
		'const WAIT = { timeout: 10_000 };',
		'vi.setConfig({ testTimeout: 15_000 });',
		"it('x', f, 15_000);",
		"it('5000', f);",
		"it.each([1, 2])('%i', f);",
		"toast.push({ text: 'Soon', timeout: 1000 });"
	])('allows %s', (code) => {
		expect(problems(code)).toEqual([]);
	});
});
