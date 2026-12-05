// The download-client list of `integrations.clients` (B-settings-sections part a): the shape the
// cards edit, and the pure helpers around it. A client's password is not part of this value:
// the server never sends it, and the cards never stage one (see ClientCard.svelte).
export interface Client {
	id: string;
	name: string;
	kind: string;
	url: string;
	username: string;
	category: string;
	save_path: string;
	paused: boolean;
	/**
	 * Whether the password may go over plain http to a public address. Absent on a client saved
	 * before Lodestar asked (it keeps working, with a warning, until the user chooses); a new
	 * client starts with `false`.
	 */
	allow_plain_http?: boolean;
}

export const MAX_CLIENTS = 8;

/** The kinds a client can be, named the way their projects name themselves. */
export const KINDS = [
	{ value: 'qbittorrent', label: 'qBittorrent' },
	{ value: 'transmission', label: 'Transmission' },
	{ value: 'deluge', label: 'Deluge' },
	{ value: 'rtorrent', label: 'rTorrent' },
	{ value: 'aria2', label: 'Aria2' }
] as const;

const text = (v: unknown) => (typeof v === 'string' ? v : '');

/** Reads the field's value as a list of clients; anything else is an empty list. */
export function toClients(value: unknown): Client[] {
	if (!Array.isArray(value)) return [];
	return value
		.filter((v): v is Record<string, unknown> => typeof v === 'object' && v !== null)
		.map((v) => ({
			id: text(v.id),
			name: text(v.name),
			kind: text(v.kind) || 'qbittorrent',
			url: text(v.url),
			username: text(v.username),
			category: text(v.category),
			save_path: text(v.save_path),
			paused: v.paused === true,
			...(typeof v.allow_plain_http === 'boolean' ? { allow_plain_http: v.allow_plain_http } : {})
		}));
}

/** The first `client-N` not in use: ids are lowercase letters, digits and `-`. */
export function newId(list: Client[]): string {
	const used = new Set(list.map((c) => c.id));
	for (let n = 1; ; n++) if (!used.has(`client-${n}`)) return `client-${n}`;
}

export function blankClient(list: Client[]): Client {
	return {
		id: newId(list),
		name: '',
		kind: 'qbittorrent',
		url: '',
		username: '',
		category: '',
		save_path: '',
		paused: false,
		allow_plain_http: false
	};
}

/** Whether the address is plain http, where the password would travel unencrypted. */
export function isPlainHttp(url: string): boolean {
	return /^http:\/\//i.test(url.trim());
}

/** Whether two addresses name the same server: scheme, host and port. */
export function sameServer(a: string, b: string): boolean {
	try {
		return new URL(a.trim()).origin === new URL(b.trim()).origin;
	} catch {
		return a.trim() === b.trim();
	}
}

/**
 * A client after `change`. The plain-http choice belongs to the saved server and kind: moved to
 * another, it starts refused unless the change sets it; moved back, it is the saved one again.
 */
export function withChange(client: Client, change: Partial<Client>, saved?: Client): Client {
	const next: Client = { ...client, ...change };
	if (!('url' in change || 'kind' in change) || 'allow_plain_http' in change) return next;
	if (saved && saved.kind === next.kind && sameServer(saved.url, next.url)) {
		if (saved.allow_plain_http === undefined) delete next.allow_plain_http;
		else next.allow_plain_http = saved.allow_plain_http;
	} else {
		next.allow_plain_http = false;
	}
	return next;
}

/** Whether the host is written as an address on this machine or the local network. */
export function isLocalAddress(url: string): boolean {
	let host: string;
	try {
		host = new URL(url.trim()).hostname.toLowerCase();
	} catch {
		return false;
	}
	return (
		host === 'localhost' ||
		host === '[::1]' ||
		/^(127|10)\.\d+\.\d+\.\d+$/.test(host) ||
		/^192\.168\.\d+\.\d+$/.test(host) ||
		/^172\.(1[6-9]|2\d|3[01])\.\d+\.\d+$/.test(host)
	);
}

export function move<T>(list: T[], from: number, to: number): T[] {
	if (to < 0 || to >= list.length || from === to) return list;
	const next = [...list];
	next.splice(to, 0, next.splice(from, 1)[0]!);
	return next;
}
