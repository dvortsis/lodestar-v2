// Start here's Backups row (X-aud-backup-truthful): 1.0 has no backup schedule (owner-decisions
// §2.107, item 69), so the row offers the command-line backup and opens the guide's section in a
// new tab, rather than a schedule on General that doesn't exist.
import { expect, it, vi } from 'vitest';
import { render, waitFor, within } from '@testing-library/svelte';
import { BACKUP_GUIDE } from './logic';
import OverviewScreen from './OverviewScreen.svelte';

vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
// Health never answers; the settings index has no sections, so Start here is the basics alone.
vi.mock('$lib/api/client', () => ({
	api: { get: () => new Promise(() => {}) },
	isAbort: () => true
}));
vi.mock('../form/schema', () => ({
	loadSettingsIndex: () => Promise.resolve({ sections: [], spec: () => undefined }),
	fieldAnchor: (key: string) => key
}));

it('offers the command-line backup, opening the guide in a new tab', async () => {
	const { getAllByTestId } = render(OverviewScreen);
	const rows = await waitFor(() => getAllByTestId('start-row'), { timeout: 10_000 });
	const row = rows.find((r) => r.textContent?.includes('Backups'))!;
	expect(row).toBeDefined();
	const link = within(row).getByRole('link');
	expect(link.textContent?.replace(/\s+/g, ' ').trim()).toBe(
		'Back up from the command line (opens in a new tab)'
	);
	expect(link.getAttribute('href')).toBe(BACKUP_GUIDE);
	expect(link.getAttribute('target')).toBe('_blank');
	expect(link.getAttribute('rel')).toBe('noopener noreferrer');
	expect(row.textContent).not.toContain('Set a schedule');
	// Every other row still opens its screen in the app.
	const others = rows.filter((r) => r !== row).map((r) => within(r).getByRole('link'));
	expect(others.map((a) => a.getAttribute('href'))).toEqual([
		'/settings/integrations',
		'/settings/notifications',
		'/settings/updates',
		'/settings/security'
	]);
	for (const a of others) expect(a.getAttribute('target')).toBeNull();
});
