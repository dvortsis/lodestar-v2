// DR-a-22: the screens that can't act here, asked through the real registry. Companions is the one
// screen with a check: off (`503 companions_unavailable`) hides it; on, or a check that fails for
// any other reason (signed out, offline, another error), keeps it.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { screens } from './screens';

// The answer is kept for the page load: each test loads the module afresh.
const hiddenScreens = async () => (await import('./find-keys')).hiddenScreens();

const json = (status: number, body: unknown) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { 'Content-Type': 'application/json' }
	});
const refuse = (status: number, code: string) => json(status, { error: { code, message: 'x' } });

let reply: () => Response | Promise<Response>;
let asked: string[];

beforeEach(() => {
	vi.resetModules();
	asked = [];
	reply = () => json(200, { companions: [] });
	vi.stubGlobal('fetch', async (url: string) => {
		asked.push(String(url));
		return reply();
	});
});
afterEach(() => {
	vi.unstubAllGlobals();
});

describe('hidden screens', () => {
	it('only Companions has a check', async () => {
		const modules = await Promise.all(screens.map((s) => s.iconLoad?.()));
		expect(screens.filter((_, i) => modules[i]?.available).map((s) => s.id)).toEqual([
			'companions'
		]);
	});

	it('hides Companions while companions are off in this process', async () => {
		reply = () => refuse(503, 'companions_unavailable');
		expect([...(await hiddenScreens())]).toEqual(['companions']);
		expect(asked).toEqual(['/api/v1/companions']);
	});

	it('keeps every screen while companions are on', async () => {
		expect((await hiddenScreens()).size).toBe(0);
	});

	for (const [what, answer] of [
		['signed out', () => refuse(401, 'login_required')],
		['another 503', () => refuse(503, 'unavailable')],
		['a server error', () => refuse(500, 'internal')],
		[
			'no network',
			() => {
				throw new TypeError('offline');
			}
		]
	] as const) {
		it(`keeps Companions when the check fails (${what})`, async () => {
			reply = answer;
			expect((await hiddenScreens()).size).toBe(0);
		});
	}

	it('asks once per page load, for the navigation and Settings search alike', async () => {
		reply = () => refuse(503, 'companions_unavailable');
		const { hiddenScreens: ask } = await import('./find-keys');
		const first = await ask();
		reply = () => json(200, { companions: [] });
		expect(await ask()).toBe(first);
		expect([...first]).toEqual(['companions']);
		expect(asked).toHaveLength(1);
	});
});
