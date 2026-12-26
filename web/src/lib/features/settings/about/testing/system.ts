// A made-up `GET /system` answer for About's unit tests.
import type { System } from '../logic';

export const info = (over: Partial<System> = {}): System =>
	({
		address_change: null,
		build: {
			commit: '0123456789abcdef0123456789abcdef01234567',
			date: 1_700_000_000,
			rustc: 'rustc 1.90.0',
			target: 'x86_64-unknown-linux-musl',
			ui_build_id: 'ui-1'
		},
		channel: 'stable',
		connections: [],
		data: {
			cold_bytes: null,
			database_bytes: 1024,
			dir: '/home/someone/lodestar',
			filesystem_warning: null,
			free_bytes: null,
			index_bytes: null,
			logs_bytes: null
		},
		data_formats: { index: 'v3-t2', rebuild: null, store_schema: 12 },
		deployment: { image_digest: null, image_tag: '0.5.2', kind: 'docker' },
		diagnostics: {
			changed: [{ name: 'network.proxy_url', source: 'env' }],
			logging: 'normal',
			recent_errors: 0
		},
		fixture: false,
		host: {
			arch: 'x86_64',
			cpus: 4,
			memory_bytes: 2 ** 31,
			os: 'linux',
			time_zone: 'Europe/Berlin'
		},
		repository: 'https://github.com/example/lodestar',
		restart: {} as System['restart'],
		restart_required: [],
		started_at: 1_700_000_000,
		uptime_s: 90,
		version: '0.5.2',
		...over
	}) as System;
