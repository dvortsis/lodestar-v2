// The made-up server state behind the Settings → About specs.
import type { components } from '../../src/lib/api/schema';

type Index = components['schemas']['SettingsIndex'];
export type System = components['schemas']['SystemInfo'];
export type Updates = components['schemas']['UpdatesStatus'];

export const index = { sections: [] } as unknown as Index;
export const NOW = Math.floor(Date.now() / 1000);

export const system = (over: Partial<System> = {}): System =>
	({
		address_change: null,
		build: {
			commit: '0123456789abcdef0123456789abcdef01234567',
			date: 1_760_000_000,
			rustc: 'rustc 1.90.0',
			target: 'x86_64-unknown-linux-musl',
			ui_build_id: null
		},
		channel: 'stable',
		connections: [
			{
				added: null,
				kind: 'dht',
				state: 'on',
				count: null,
				last_checked_at: null,
				settings: 'crawler'
			},
			{
				added: null,
				kind: 'blocklist_subscriptions',
				state: 'on',
				count: 2,
				last_checked_at: NOW - 3600,
				settings: 'filters'
			},
			{
				added: null,
				kind: 'trackers',
				state: 'on',
				count: 10,
				last_checked_at: null,
				settings: 'trackers'
			},
			{
				added: null,
				kind: 'companions',
				state: 'on',
				count: 1,
				last_checked_at: null,
				settings: 'companions'
			},
			{
				added: null,
				kind: 'updates',
				state: null,
				count: null,
				last_checked_at: null,
				settings: 'updates'
			},
			{
				added: null,
				kind: 'workers',
				state: 'off',
				count: 0,
				last_checked_at: null,
				settings: 'workers'
			}
		],
		data: {
			cold_bytes: null,
			database_bytes: 5_000_000,
			dir: '/data',
			filesystem_warning: null,
			free_bytes: 90_000_000_000,
			index_bytes: 20_000_000,
			logs_bytes: null
		},
		data_formats: { index: 'v3-t2', rebuild: null, store_schema: 12 },
		deployment: { image_digest: null, image_tag: '0.5.2', kind: 'docker' },
		diagnostics: {
			changed: [{ name: 'network.port', source: 'env' }],
			logging: 'normal',
			recent_errors: 0
		},
		fixture: false,
		host: { arch: 'x86_64', cpus: 4, memory_bytes: 8_000_000_000, os: 'linux', time_zone: 'UTC' },
		repository: 'https://github.com/example/lodestar',
		restart: { can_restart: false, pending: false },
		restart_required: [],
		started_at: NOW - 7200,
		uptime_s: 7200,
		version: '0.5.2',
		...over
	}) as unknown as System;

export const updates = (over: Partial<Updates> = {}): Updates =>
	({
		capability: { can_install: false, reason: null },
		history: [],
		notices: [],
		pending: null,
		policy: {},
		releases: [],
		rollback: {},
		running: {
			channel: 'stable',
			image_version: null,
			overlay: false,
			revoked_key: false,
			version: '0.5.2',
			withdrawn: false
		},
		status: { checked_at: NOW - 600, error: null, next_check_at: null, state: 'ok' },
		unavailable: null,
		...over
	}) as unknown as Updates;
