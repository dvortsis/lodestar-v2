// Settings → Sources by keyboard alone, with axe (X-source-says-listener): a source refused at its
// address on this computer names who listens there, and the approval takes the tick and the
// password. Waits are conditions only.
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import { dht, source } from '../src/lib/features/sources/fixtures';

const expect = baseExpect.configure({ timeout: 10_000 });

const LISTENER = { port: 9696, kind: 'account', id: '998', name: 'prowlarr' };
const prowlarr = source({
	id: 5,
	name: 'Prowlarr / Jackett',
	consent: 'account',
	enabled: true,
	state: 'enabled',
	endpoints: ['http://127.0.0.1:9696'],
	health: { ...dht.health, last_failure: 'listener_untrusted' }
});

test('keyboard: a refused source leads to the approval of who listens there', async ({
	page,
	mock
}) => {
	new SettingsBackend().attach(mock as unknown as MockLike);
	const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
	let approvals: object[] = [];
	const sent: object[] = [];
	on('listSources', () => ({ status: 200, body: { sources: [dht, prowlarr] } }));
	on('listListenerApprovals', () => ({ status: 200, body: { approvals } }));
	on('nameSourceListener', () => ({ status: 200, body: { listener: LISTENER } }));
	on('approveListener', (req: { postDataJSON(): object }) => {
		sent.push(req.postDataJSON());
		approvals = [LISTENER];
		return { status: 200, body: LISTENER };
	});

	await page.goto('/settings/sources');
	const note = page.getByTestId('source-5-listener');
	await expect(note).toContainText('is listening on this source');
	const see = page.getByRole('button', { name: 'See who runs it Prowlarr / Jackett' });
	await see.focus();
	await page.keyboard.press('Enter');
	const panel = page.getByTestId('listener-approval');
	await expect(panel).toContainText('prowlarr, is listening on port 9696');
	await expect(note.getByText('Found who listens on port 9696.')).toBeVisible();
	await expectNoA11yViolations(page);

	await page.keyboard.press('Tab');
	await expect(panel.getByRole('checkbox')).toBeFocused();
	await page.keyboard.press('Space');
	await page.keyboard.press('Tab');
	await expect(panel.getByLabel('Your Lodestar password')).toBeFocused();
	await page.keyboard.type('e2e-admin-password');
	await page.keyboard.press('Tab');
	await expect(panel.getByRole('button', { name: 'Approve', exact: true })).toBeFocused();
	await page.keyboard.press('Enter');
	await expect(note).toContainText('Lodestar tries again within 15 minutes.');
	// The step is gone with its button: focus is on the approval it made.
	await expect(note.getByText('Approved: prowlarr on port 9696')).toBeFocused();
	await expectNoA11yViolations(page);
	expect(sent).toEqual([{ port: 9696, listener_id: '998', password: 'e2e-admin-password' }]);
});

test('keyboard: a long program path wraps at 360 px', async ({ page, mock }) => {
	new SettingsBackend().attach(mock as unknown as MockLike);
	const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
	const path = `C:\\ProgramData\\${'Prowlarr-with-a-long-folder-name'.repeat(3)}\\Prowlarr.exe`;
	const program = {
		port: 9696,
		kind: 'program',
		id: `4120:7:1:${path}`,
		name: path,
		pid: 4120,
		started: '2026-12-16T09:45:38Z',
		session: 1
	};
	on('listSources', () => ({ status: 200, body: { sources: [prowlarr] } }));
	on('listListenerApprovals', () => ({ status: 200, body: { approvals: [] } }));
	on('nameSourceListener', () => ({ status: 200, body: { listener: program } }));
	await page.setViewportSize({ width: 360, height: 800 });
	await page.goto('/settings/sources');
	await page.getByRole('button', { name: 'See who runs it Prowlarr / Jackett' }).focus();
	await page.keyboard.press('Enter');
	await expect(page.getByTestId('listener-approval')).toContainText('Prowlarr.exe');
	const sideways = () =>
		page.evaluate(
			() => document.documentElement.scrollWidth - document.documentElement.clientWidth
		);
	expect(await sideways()).toBe(0);
	await expectNoA11yViolations(page);
});
