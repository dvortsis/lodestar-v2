// X-vpn-bind-ui: what the context bar says while the crawl's VPN interface is down
// (`GET /crawler` `state: "vpn_down"`, with `interface: {interface, state, reason}`). Worded as the
// crawl protecting the person, never as a fault of theirs (docs/ui-glossary.md `vpn_down`).
import { m } from '$lib/paraglide/messages.js';
import type { CrawlerStatus } from './state.svelte';

const reasons: Record<string, (p: { interface: string }) => string> = {
	missing: (p) => m.insights_overview_vpn_reason_missing(p),
	down: (p) => m.insights_overview_vpn_reason_down(p),
	no_address: (p) => m.insights_overview_vpn_reason_no_address(p),
	bind_failed: (p) => m.insights_overview_vpn_reason_bind_failed(p),
	unsupported: () => m.insights_overview_vpn_reason_unsupported(),
	// X-vpn-weak-host-check: Windows settings that could send pinned crawl traffic off the VPN.
	weak_host_send: () => m.insights_overview_vpn_reason_host_model(),
	forwarding: () => m.insights_overview_vpn_reason_host_model(),
	host_model_unreadable: () => m.insights_overview_vpn_reason_host_model_unreadable()
};

/** The sentence for a crawl held by its VPN interface; null while the crawl isn't held by it. */
export function vpnDownText(crawler: CrawlerStatus | undefined): string | null {
	if (crawler?.state !== 'vpn_down') return null;
	const name = crawler.interface?.interface ?? '';
	const code = crawler.interface?.reason ?? '';
	const why = Object.hasOwn(reasons, code)
		? reasons[code]!({ interface: name })
		: m.insights_overview_vpn_reason_unknown({ interface: name });
	return m.insights_overview_vpn_down({ reason: why });
}
