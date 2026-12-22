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
	let kept = false;
	const seen = (e: MouseEvent) => {
		if (e.target === link) kept = !e.defaultPrevented;
		else opened.push((e.target as HTMLAnchorElement).href);
		e.preventDefault(); // no navigation in the test
	};
	addEventListener('click', seen);
	const e = new MouseEvent('click', { bubbles: true, cancelable: true, ...init });
	link.dispatchEvent(e);
	await done;
	removeEventListener('click', seen);
	return { kept, opened, asked: fetch.mock.calls.map(([, i]) => JSON.parse(i.body)) };
}

it('downloads with the ticket it asked for', async () => {
	const url = '/api/v1/export?format=bitmagnet&ticket=1.a';
	const { kept, opened, asked } = await click(() => Response.json({ url }));
	expect(kept).toBe(false);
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

it('stays put when signed out, and asks for the plain address on another failure', async () => {
	const error = (status: number, code: string) => () =>
		Response.json({ error: { code, message: '' } }, { status });
	expect((await click(error(401, 'login_required'))).opened).toEqual([]);
	expect((await click(error(500, 'internal'))).opened).toEqual([
		location.origin + '/api/v1/export?format=bitmagnet'
	]);
});
