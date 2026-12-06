import { describe, expect, it } from 'vitest';
import { NOTIFICATIONS_LINK_ENABLED } from './notifications-link';

describe('the notifications link (U20)', () => {
	// X-notify-dispatch flips it, in the same PR that makes the channels send.
	it('ships hidden until notifications actually send', () => {
		expect(NOTIFICATIONS_LINK_ENABLED).toBe(false);
	});
});
