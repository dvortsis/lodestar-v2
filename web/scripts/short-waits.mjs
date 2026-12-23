// ESLint selectors for waits that give up too soon in Vitest tests. The repo's waits are at least
// 10 s, so tests pass on the slowest CI runner (CLAUDE.md). vitest-setup.ts and vite.config.ts set
// that as the default; these catch a call that sets less, and a test's own limit that would end
// before a 10 s wait inside it does. A wait that ends as soon as its condition holds costs nothing.
const WAIT = '/^(waitFor|waitUntil|waitForElementToBeRemoved|poll|find(All)?By\\w+)$/';
const WAIT_CALL = `CallExpression:matches([callee.name=${WAIT}], [callee.property.name=${WAIT}])`;

// `it(…)`, `it.only(…)`, `it.concurrent.only(…)`, `it.each(…)(…)`, `it.concurrent.each(…)(…)`, and
// the two `each` forms with a template table.
const TEST = '/^(it|test|describe|suite|beforeEach|beforeAll|afterEach|afterAll)$/';
const callee = ['', 'object.', 'object.object.'].flatMap((o) => [
	`[callee.${o}name=${TEST}]`,
	`[callee.callee.${o}name=${TEST}]`,
	`[callee.tag.${o}name=${TEST}]`
]);
const TEST_CALL = `CallExpression:matches(${callee.join(', ')})`;

/** A number under `key` in an object literal given to `parent`, `as const` or not. */
const option = (parent, key, limit) =>
	['', ' > TSAsExpression'].map(
		(as) =>
			`${parent}${as} > ObjectExpression > Property:matches([key.name="${key}"], [key.value="${key}"]) > Literal[value${limit}]`
	);
const argument = (parent, limit) => `${parent} > Literal.arguments[raw=/^[0-9]/][value${limit}]`;

const say = (message, selectors) => selectors.map((selector) => ({ selector, message }));

export const SHORT_WAITS = [
	...say(
		'A wait gives up after less than 10 s. Leave the limit out: the default is 10 s (vitest-setup.ts).',
		[
			// `waitFor(f, { timeout: 2000 })`, `findByRole(role, {}, { timeout: 2000 })`, `expect.poll(…)`
			...option(WAIT_CALL, 'timeout', '<10000'),
			// `const WAIT = { timeout: 2000 }`, passed to waits by name
			...option('VariableDeclarator', 'timeout', '<10000'),
			...option('CallExpression[callee.name="configure"]', 'asyncUtilTimeout', '<10000'),
			// `vi.waitFor(f, 2000)`
			argument(WAIT_CALL, '<10000')
		]
	),
	...say(
		"A test's limit must be longer than the 10 s waits inside it. Leave it out: the default is 20 s (vite.config.ts).",
		[
			// `it('…', { timeout: 5000 }, f)`, `it('…', f, 5000)`
			...option(TEST_CALL, 'timeout', '<=10000'),
			argument(TEST_CALL, '<=10000'),
			...option('CallExpression[callee.property.name="setConfig"]', 'testTimeout', '<=10000'),
			...option('CallExpression[callee.property.name="setConfig"]', 'hookTimeout', '<=10000')
		]
	)
];
