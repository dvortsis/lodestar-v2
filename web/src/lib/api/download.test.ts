import { afterEach, expect, it, vi } from 'vitest';
import { ticketed } from './download';

afterEach(() => {
	vi.unstubAllGlobals();
	document.body.replaceChildren();
});

/** Clicks a download link; returns whether the browser kept the click, and what was clicked next. */
async function click(answer: () => Response, init: MouseEventInit = {}) {
	const fetch = vi.fn<(url: string, init: { body: string }) => Promise<Response>>(async () =>
		answer()
	);
	vi.stubGlobal('fetch', fetch);
	const link = document.createElement('a');
	link.href = '/api/v1/export?format=bitmagnet';
	link.download = '';
	document.body.append(link);
	let done: Promise<void> | undefined;
	link.addEventListener('click', (e) => {
		done = ticketed(e as never);
	});
	const opened: string[] = [];
	let asFile = false;
	let kept = false;
	const seen = (e: MouseEvent) => {
		if (e.target === link) kept = !e.defaultPrevented;
		else {
			opened.push((e.target as HTMLAnchorElement).href);
			asFile = (e.target as HTMLAnchorElement).hasAttribute('download');
		}
		e.preventDefault(); // no navigation in the test
	};
	addEventListener('click', seen);
	const e = new MouseEvent('click', { bubbles: true, cancelable: true, ...init });
	link.dispatchEvent(e);
	await done;
	removeEventListener('click', seen);
	return { kept, asFile, opened, asked: fetch.mock.calls.map(([, i]) => JSON.parse(i.body)) };
}

const error = (status: number, code: string) => () =>
	Response.json({ error: { code, message: '' } }, { status });

it('downloads with the ticket it asked for', async () => {
	const url = '/api/v1/export?format=bitmagnet&ticket=1.a';
	const { kept, asFile, opened, asked } = await click(() => Response.json({ url }));
	expect([kept, asFile]).toEqual([false, true]);
	expect(asked).toEqual([{ path: '/api/v1/export?format=bitmagnet' }]);
	expect(opened).toEqual([location.origin + url]);
	expect(document.querySelectorAll('a')).toHaveLength(1);
});

it('leaves a click that opens a tab to the browser', async () => {
	const keys = [{ ctrlKey: true }, { metaKey: true }, { shiftKey: true }, { altKey: true }];
	for (const how of [...keys, { button: 1 }]) {
		const { kept, opened, asked } = await click(() => Response.json({}), how);
		expect([kept, opened, asked]).toEqual([true, [], []]);
	}
});

it('stays put when signed out', async () => {
	expect((await click(error(401, 'login_required'))).opened).toEqual([]);
});

it('opens the plain address as a page on another failure', async () => {
	const { opened, asFile } = await click(error(500, 'internal'));
	expect(opened).toEqual([location.origin + '/api/v1/export?format=bitmagnet']);
	expect(asFile).toBe(false);
});

it('opens the plain address when a proxy in front asks for its own sign-in', async () => {
	const { opened, asFile } = await click(() => new Response('<h1>Sign in</h1>', { status: 401 }));
	expect(opened).toEqual([location.origin + '/api/v1/export?format=bitmagnet']);
	expect(asFile).toBe(false);
});

it('stays a download when the server cannot be reached, so the page is not lost', async () => {
	const { opened, asFile } = await click(() => {
		throw new TypeError('offline');
	});
	expect(opened).toHaveLength(1);
	expect(asFile).toBe(true);
});
