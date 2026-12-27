// Why nothing crawls once the first crawl's question is answered: the VPN interface it was limited
// to isn't there. The wizard says it above its steps; loaded on demand, beside the wizard's page.
import { api } from '$lib/api/client';
import { events } from '$lib/state/events.svelte';
import { vpnDownText } from '../insights/overview/vpn';

/** The sentence for the VPN's hold, null without one. */
export const vpnHold = async (): Promise<string | null> =>
	vpnDownText(await api.get('/crawler').catch(() => undefined));

/** Follows the crawl's live state: `set` gets the sentence whenever the VPN goes or comes back. */
export function watchVpn(down: boolean, set: (text: string | null) => void): () => void {
	return events.on('crawler', (d) => {
		if (!!d.vpn_down === down) return;
		down = !!d.vpn_down;
		void vpnHold().then(set);
	});
}
