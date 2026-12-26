// Settings → About when a part's code can't be loaded: the section it was asked for in says so.
import { fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, expect, it, vi } from 'vitest';
import AboutScreen from './AboutScreen.svelte';
import { info } from './testing/system';

vi.setConfig({ testTimeout: 30_000 });
vi.mock('./Diagnostics.svelte', () => {
	throw new Error('chunk failed');
});
vi.mock('./Legal.svelte', () => {
	throw new Error('chunk failed');
});
vi.mock('./Licences.svelte', () => {
	throw new Error('chunk failed');
});
afterEach(() => vi.unstubAllGlobals());

it.each([
	['Report a problem', 'about-diagnostics', "Couldn't load the diagnostics."],
	['Show diagnostics', 'about-diagnostics', "Couldn't load the diagnostics."],
	['Show the Legal Notice', 'about-legal', "Couldn't open the Legal Notice."],
	['Show open-source components', 'about-licences', "Couldn't load the licence list."]
])('%s', async (button, section, text) => {
	vi.stubGlobal(
		'fetch',
		vi.fn(async (input: RequestInfo | URL) =>
			String(input).includes('/system')
				? new Response(JSON.stringify(info()), { status: 200 })
				: new Response('{}', { status: 500 })
		)
	);
	Element.prototype.scrollIntoView ??= () => {};
	render(AboutScreen);
	await fireEvent.click(await screen.findByRole('button', { name: button }, { timeout: 10_000 }));
	const alert = await screen.findByText(text, {}, { timeout: 10_000 });
	expect(alert.closest('section')!.getAttribute('aria-labelledby')).toBe(section);
});
