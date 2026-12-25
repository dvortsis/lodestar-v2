// Test data for the Workers screen: a worker as the API sends it, with sensible defaults.
import type { Worker, WorkerList } from './logic';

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
