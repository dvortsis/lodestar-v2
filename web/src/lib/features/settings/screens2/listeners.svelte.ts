// The listeners approved for an integration's port (X-sec-S6-18b): read once a test button that can
// show one is on screen, added to by an approval, and taken back by Remove approval.
import { api } from '$lib/api/client';
import type { components } from '$lib/api/schema';

export type NamedListener = components['schemas']['CompanionListener'];

class Approvals {
	list = $state<NamedListener[]>([]);
	#loading: Promise<void> | null = null;

	/** Reads the approvals once; a failure leaves the list empty and is tried again next time. */
	load(): Promise<void> {
		this.#loading ??= api
			.get('/settings/listeners')
			.then((r) => {
				this.list = r.approvals;
			})
			.catch(() => {
				this.#loading = null;
			});
		return this.#loading;
	}

	/** The one approved for `port`, if any. */
	at(port: number | null): NamedListener | undefined {
		return port === null ? undefined : this.list.find((l) => l.port === port);
	}

	/** Reads the approvals again: after a test, so one a save took back goes from the screen. */
	refresh(): Promise<void> {
		this.#loading = null;
		return this.load();
	}

	/** Forgets what was read (tests). */
	reset() {
		this.list = [];
		this.#loading = null;
	}

	add(l: NamedListener) {
		this.list = [...this.list.filter((o) => o.port !== l.port), l];
	}

	/** Takes back the approval for `port`; an error's message, or null. */
	async remove(port: number): Promise<string | null> {
		try {
			await api.delete('/settings/listener/{port}', { path: { port } });
		} catch (e) {
			// Already gone is what was asked for.
			if (!(e instanceof Error && 'code' in e && e.code === 'no_approval'))
				return e instanceof Error ? e.message : String(e);
		}
		this.list = this.list.filter((l) => l.port !== port);
		return null;
	}
}

export const approvals = new Approvals();

/** The port an address reaches: its own, else its scheme's. Null for one that doesn't read as one. */
export function portOf(url: string): number | null {
	const m =
		/^(https?):\/\/(?:[^@/?#]*@)?(?:\[[^\]/?#]*\]|[^:/?#]*)(?::(\d{1,5}))?(?:[/?#]|$)/i.exec(
			url.trim()
		);
	if (!m) return null;
	if (m[2]) {
		const port = Number(m[2]);
		return port <= 65535 ? port : null;
	}
	return m[1]?.toLowerCase() === 'https' ? 443 : 80;
}
