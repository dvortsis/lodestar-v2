import { describe, expect, it } from 'vitest';
import { vpnDownText } from './vpn';
import type { CrawlerStatus } from './state.svelte';

const status = (over: Partial<CrawlerStatus> = {}): CrawlerStatus => ({
	dht: null,
	fetch: { in_flight: 0, lookups: 0, queued: 0 },
	intensity: 'balanced',
	intensity_env: null,
	interface: null,
	paused: false,
	since: 0,
	state: 'running',
	...over
});
const down = (reason: string | null) =>
	status({ state: 'vpn_down', interface: { interface: 'wg0', state: 'down', reason } });

describe('vpnDownText', () => {
	it('says nothing while the crawl is not held by its VPN interface', () => {
		expect(vpnDownText(undefined)).toBeNull();
		expect(vpnDownText(status())).toBeNull();
		expect(vpnDownText(status({ state: 'paused', paused: true }))).toBeNull();
		expect(
			vpnDownText(status({ interface: { interface: 'wg0', state: 'up', reason: null } }))
		).toBeNull();
	});

	it('names the interface and the reason, as protection rather than a fault', () => {
		const text = vpnDownText(down('missing'))!;
		expect(text).toContain('VPN down');
		expect(text).toContain("wg0 isn't there");
		expect(text).toContain('resumes on its own');
		expect(vpnDownText(down('down'))).toContain('wg0 is down');
		expect(vpnDownText(down('no_address'))).toContain('wg0 has no address yet');
		expect(vpnDownText(down('bind_failed'))).toContain('Linux 5.7');
		expect(vpnDownText(down('unsupported'))).toContain("this system can't limit crawling");
	});

	it('words a reason it does not know, or none, without failing', () => {
		expect(vpnDownText(down('something_new'))).toContain("wg0 can't be used");
		expect(vpnDownText(down(null))).toContain("wg0 can't be used");
	});
});
