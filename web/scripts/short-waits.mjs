// ESLint selectors for waits that give up too soon in Vitest tests. The repo's waits are at least
// 10 s, so tests pass on the slowest CI runner (CLAUDE.md). vitest-setup.ts and vite.config.ts set
// that as the default; these catch a call that sets less, and a test's own limit that would end
// before a 10 s wait inside it does. A wait that ends as soon as its condition holds costs nothing.
const WAIT = '/^(waitFor|waitUntil|waitForElementToBeRemoved|poll|find(All)?By\\w+)$/';
const CALL = `CallExpression:matches([callee.name=${WAIT}], [callee.property.name=${WAIT}])`;
const TEST = '/^(it|test|beforeEach|beforeAll|afterEach|afterAll)$/';

const wait =
	'A wait gives up after less than 10 s. Leave the limit out: the default is 10 s (vitest-setup.ts).';
const test =
	"A test's limit must be longer than the 10 s waits inside it. Leave it out: the default is 20 s (vite.config.ts).";

export const SHORT_WAITS = [
	// `waitFor(f, { timeout: 2000 })`, `findByRole(role, {}, { timeout: 2000 })`, `expect.poll(…)`
	{
		selector: `${CALL} > ObjectExpression > Property[key.name="timeout"] > Literal[value<10000]`,
		message: wait
	},
	// `vi.waitFor(f, 2000)`
	{
		selector:
			'CallExpression[callee.property.name=/^(waitFor|waitUntil)$/] > Literal.arguments[raw=/^[0-9]/][value<10000]',
		message: wait
	},
	// `const WAIT = { timeout: 2000 }`, passed to waits by name
	{
		selector:
			'VariableDeclarator > ObjectExpression > Property[key.name="timeout"] > Literal[value<10000]',
		message: wait
	},
	{
		selector: 'Property[key.name="asyncUtilTimeout"] > Literal[value<10000]',
		message: wait
	},
	{
		selector: 'Property[key.name=/^(testTimeout|hookTimeout)$/] > Literal[value<=10000]',
		message: test
	},
	// `it('…', f, 5000)`, `it.only(…)`, `it.each(…)('…', f, 5000)`
	{
		selector: `CallExpression:matches([callee.name=${TEST}], [callee.object.name=${TEST}], [callee.callee.object.name=${TEST}]) > Literal.arguments[raw=/^[0-9]/][value<=10000]`,
		message: test
	}
];
