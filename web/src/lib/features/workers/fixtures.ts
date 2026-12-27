// Test data for the Workers screen: a worker as the API sends it, with sensible defaults.
import type { TokenCreated, Worker, WorkerList } from './logic';

export function worker(id: number, over: Partial<Worker> = {}): Worker {
	return {
		id,
		name: `w-${id}`,
		status: 'online',
		paused: false,
		clock_skewed: false,
		clock_offset_ms: 12,
		claimed: 100,
		fetched: 80,
		processed: 60,
		cpu_permille: 250,
		rss_mb: 512,
		spool_bytes: 2048,
		last_seen_at: 1_700_000_000,
		external_ips: ['203.0.113.7'],
		leases: 3,
		pool_cap: 64,
		budget: { cpu_permille: 1000, down_kbps: 0, up_kbps: 0, ram_mb: 0 },
		intensity: 'balanced',
		dht: 'auto',
		quarantine: null,
		connected_since: null,
		display_name: null,
		drained: false,
		version: null,
		vpn_down: false,
		...over
	};
}

export const list = (workers: Worker[], over: Partial<WorkerList> = {}): WorkerList => ({
	allowed: true,
	start_failure: null,
	// The server's counts, as it reckons them (crates/api/src/dto/workers.rs).
	offline: workers.filter((w) => w.status === 'offline' && !w.drained).length,
	skewed: workers.filter((w) => w.clock_skewed && w.status !== 'offline').length,
	workers,
	...over
});

/** The commands of a new join token, as the server writes them: `join_commands` in
 *  crates/api/src/workers.rs. Keep the two in step. */
export function joinCommands(
	address: string,
	token: string,
	name: string
): TokenCreated['commands'] {
	const image = 'ghcr.io/dvortsis/lodestar-v2:latest';
	return {
		cli: `printf '%s\\n' '${token}' | lodestar worker --join '${address}' --token-file -`,
		cli_read: `( read -rs -p 'Join token: ' LODESTAR_JOIN_TOKEN && echo && printf '%s\\n' "$LODESTAR_JOIN_TOKEN" | lodestar worker --join '${address}' --token-file - )`,
		docker_run: `docker run -d --name lodestar-${name} --restart unless-stopped -p 6882:6881/udp -e LODESTAR_JOIN='${address}' -e LODESTAR_TOKEN='${token}' -v lodestar-${name}:/data ${image} worker`,
		compose: [
			'services:',
			`  lodestar-${name}:`,
			`    image: ${image}`,
			'    command: worker',
			'    restart: unless-stopped',
			'    ports:',
			'      - "6882:6881/udp"',
			'    environment:',
			`      LODESTAR_JOIN: "${address}"`,
			'      # Used once to join; remove it after the worker has joined.',
			`      LODESTAR_TOKEN: "${token}"`,
			'    volumes:',
			`      - lodestar-${name}:/data`,
			'volumes:',
			`  lodestar-${name}:`,
			''
		].join('\n'),
		unraid: `In the Lodestar Worker template, set Join address to ${address} and Join token to the token above. After it joins, clear the Join token field.`,
		windows: `In the Lodestar installer, choose "Join an existing Lodestar", then enter ${address} and paste the token above.`
	};
}
