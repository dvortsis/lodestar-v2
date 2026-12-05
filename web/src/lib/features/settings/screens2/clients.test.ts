// The plain-http choice follows the saved server and kind (X-sec-S7-01-04).
import { describe, expect, it } from 'vitest';
import { blankClient, sameServer, withChange, type Client } from './clients';

const base: Client = {
	...blankClient([]),
	id: 'home',
	kind: 'qbittorrent',
	url: 'http://seedbox.example:8080/',
	allow_plain_http: true
};

describe('sameServer', () => {
	it.each([
		['http://a.example:8080/', 'http://a.example:8080/sub/', true],
		['http://a.example:8080/', 'http://A.example:8080', true],
		['http://a.example:8080/', 'http://a.example:8081/', false],
		['http://a.example/', 'https://a.example/', false],
		['http://a.example/', 'http://b.example/', false],
		['not a url', 'not a url', true],
		['not a url', 'http://a.example/', false]
	])('%s vs %s: %s', (a, b, same) => {
		expect(sameServer(a, b)).toBe(same);
	});
});

describe('withChange', () => {
	const saved = { ...base };
	it.each<[string, Client, Partial<Client>, Client | undefined, boolean | undefined]>([
		['a path-only edit keeps it', base, { url: 'http://seedbox.example:8080/sub/' }, saved, true],
		['another server resets it', base, { url: 'http://other.example:8080/' }, saved, false],
		['another kind resets it', base, { kind: 'deluge' }, saved, false],
		['no saved client resets it', base, { url: 'http://seedbox.example:8080/x' }, undefined, false],
		[
			'back to the saved server restores it',
			{ ...base, url: 'http://other.example/', allow_plain_http: false },
			{ url: 'http://seedbox.example:8080/' },
			saved,
			true
		],
		[
			'back to the saved kind restores it',
			{ ...base, kind: 'deluge', allow_plain_http: false },
			{ kind: 'qbittorrent' },
			saved,
			true
		],
		[
			'back to a server saved before Lodestar asked leaves it unchosen',
			{ ...base, url: 'http://other.example/', allow_plain_http: false },
			{ url: 'http://seedbox.example:8080/' },
			{ ...saved, allow_plain_http: undefined },
			undefined
		],
		[
			'a change that sets it wins',
			base,
			{ url: 'http://other.example/', allow_plain_http: true },
			saved,
			true
		],
		['an unrelated field leaves it', base, { name: 'Renamed' }, undefined, true]
	])('%s', (_, client, change, savedClient, want) => {
		const next = withChange(client, change, savedClient);
		expect(next.allow_plain_http).toBe(want);
		if (want === undefined) expect(next).not.toHaveProperty('allow_plain_http');
	});
});
