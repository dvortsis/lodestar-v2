import { describe, expect, it } from 'vitest';
import { vpnDownText } from './vpn';
import { crawlerChanged, type CrawlerStatus } from './state.svelte';
import { healthSentence } from './health';
import { overviewFixture } from './fixtures';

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

	it('names the Windows network settings that pause a pinned crawl', () => {
		for (const code of ['weak_host_send', 'forwarding']) {
			const text = vpnDownText(down(code))!;
			expect(text).toContain('VPN down');
			expect(text).toContain('weak-host send or forwarding');
			expect(text).toContain('outside the VPN');
			expect(text).toContain('resumes on its own');
			expect(text).not.toContain("can't be used");
		}
		const unreadable = vpnDownText(down('host_model_unreadable'))!;
		expect(unreadable).toContain("Lodestar couldn't read Windows' network settings");
		expect(unreadable).not.toContain("can't be used");
	});

	it('words a reason it does not know, or none, without failing', () => {
		expect(vpnDownText(down('something_new'))).toContain("wg0 can't be used");
		expect(vpnDownText(down(null))).toContain("wg0 can't be used");
	});
});

describe('crawlerChanged', () => {
	const frame = (paused: boolean, vpn_down: 'missing' | null = null) => ({ paused, vpn_down });
	it('refetches when the VPN goes down or comes back, not on every held frame', () => {
		const up = status();
		const held = down('missing');
		expect(crawlerChanged(up, frame(true, 'missing'))).toBe(true);
		// While held, every frame reads paused: nothing changed since GET /crawler said vpn_down.
		expect(crawlerChanged(held, frame(true, 'missing'))).toBe(false);
		// Back: the frame is no longer held, though `paused` matches the person's setting.
		expect(crawlerChanged(held, frame(false))).toBe(true);
		expect(crawlerChanged(up, frame(false))).toBe(false);
	});

	it('refetches when the first crawl waits or starts, not on every waiting frame', () => {
		const waits = { paused: true, vpn_down: null, waiting: 'answer' as const };
		expect(crawlerChanged(status(), waits)).toBe(true);
		expect(crawlerChanged(status({ state: 'waiting', waiting: 'answer' }), waits)).toBe(false);
		expect(crawlerChanged(status({ state: 'waiting', waiting: 'answer' }), frame(false))).toBe(
			true
		);
		// Answered, and now for the restart.
		expect(crawlerChanged(status({ state: 'waiting', waiting: 'restart' }), waits)).toBe(true);
	});

	it("still follows the person's own pause outside the hold", () => {
		expect(crawlerChanged(status(), frame(true))).toBe(true);
		expect(crawlerChanged(status({ paused: true, state: 'paused' }), frame(true))).toBe(false);
	});
});

describe('the health sentence while the VPN is down', () => {
	it('says VPN down instead of paused', () => {
		const overview = overviewFixture({
			exceptions: [],
			kpi: { ...overviewFixture().kpi, health: { state: 'paused', reason: 'paused' } }
		});
		const input = {
			phase: 'ready' as const,
			overview,
			startup: 'no' as const,
			stalled: false,
			rangeText: 'the last 7 days',
			locale: 'en'
		};
		expect(healthSentence(input).text).toContain('Lodestar is paused');
		const vpn = healthSentence({ ...input, vpnDown: true });
		expect(vpn.kind).toBe('paused');
		expect(vpn.text).toContain('VPN down');
		expect(vpn.text).not.toContain('paused');
	});
});
