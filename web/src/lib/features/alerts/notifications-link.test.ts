import { describe, expect, it } from 'vitest';
import { notificationsPath } from './api';
import { NOTIFICATIONS_LINK_ENABLED } from './notifications-link';

describe('the notifications link (U20)', () => {
	// X-notify-dispatch flipped it, in the PR that makes alerts send.
	it('shows, and opens Settings → Notifications', () => {
		expect(NOTIFICATIONS_LINK_ENABLED).toBe(true);
		expect(notificationsPath()).toMatch(/\/settings\/notifications$/);
	});
});
