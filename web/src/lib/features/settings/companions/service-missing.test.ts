// What the Linux service can't do loads only where it's so. When it can't load, the line for a part
// that's missing stands in its place, and the folder is asked for as before.
import '$lib/ui/part/words'; // as the shell has, ahead
import { fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, expect, it, vi } from 'vitest';
import { initLocale } from '$lib/i18n/locale.svelte';
import InstallQbittorrent from '../../wizard/companion/InstallQbittorrent.svelte';
import InstallDialog from './InstallDialog.svelte';

vi.mock('./service', () => {
	throw new Error('gone');
});
afterEach(() => vi.unstubAllGlobals());

const WAIT = { timeout: 10_000 };
const offer = {
	id: 'qbittorrent',
	name: 'qBittorrent',
	version: '5.0.4',
	licence: 'GPL-2.0-or-later',
	size_bytes: 1024,
	sha256: 'ab'.repeat(32),
	disk_read_only: true,
	replaces: null,
	sandbox: { level: 'full' as const, reason: 'landlock' as const }
};

it('the install dialog says that the notice could not load', async () => {
	initLocale('en');
	render(InstallDialog, {
		offer,
		busy: false,
		error: null,
		onconfirm: () => {},
		onclose: () => {}
	});
	expect(await screen.findByTestId('part-missing', {}, WAIT)).toBeTruthy();
	expect(screen.getByLabelText('Downloads folder')).toBeTruthy();
});

it('so does the first-run wizard', async () => {
	initLocale('en');
	const row = { id: 'qbittorrent', available: '5.0.4', installed: null, refusal: null };
	const reply = (body: unknown) =>
		new Response(JSON.stringify(body), { headers: { 'content-type': 'application/json' } });
	vi.stubGlobal('fetch', async (url: string | URL | Request) =>
		String(url instanceof Request ? url.url : url).endsWith('/install')
			? reply(offer)
			: reply({ companions: [row] })
	);
	render(InstallQbittorrent, { oninstalled: () => {} });
	await fireEvent.click(
		await screen.findByRole('button', { name: 'Install qBittorrent for me' }, WAIT)
	);
	expect(await screen.findByTestId('part-missing', {}, WAIT)).toBeTruthy();
	expect(screen.getByLabelText('Downloads folder')).toBeTruthy();
});
