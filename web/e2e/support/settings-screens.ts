// Every Settings screen with the server's own fields (the golden index) and a value in each, for a
// check that covers them all. What a hand-built screen asks for beyond that is in `EXTRA`.
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
	SettingsBackend,
	type MockLike
} from '../../src/lib/features/settings/form/testing/e2e-backend';
import type { components } from '../../src/lib/api/schema';
import type { OpenApiMock } from '../mock/openapi-mock';
import { dht, nyaa, prowlarr, sourceList } from '../../src/lib/features/sources/fixtures';
import { list as workerList, worker } from '../../src/lib/features/workers/fixtures';
import { system, updates } from './about';
import { SETTINGS_INDEX } from './settings-fixture';

const FEATURES = fileURLToPath(new URL('../../src/lib/features', import.meta.url));

type Values = components['schemas']['SectionValues'];
interface Prop {
	type?: string | string[];
	enum?: unknown[];
	minimum?: number;
	writeOnly?: boolean;
	default?: unknown;
}

/** Fields whose screen needs a value that means something. */
const VALUES: Record<string, unknown> = {
	'preferences.theme': 'riverstone',
	'general.data_dir': '/data'
};

/** A value of the field's type, as a server that has it set would send. */
function valueOf(p: Prop): unknown {
	if (p.writeOnly) return null;
	if (p.default !== undefined) return p.default;
	if (p.enum) return p.enum[0];
	const type = Array.isArray(p.type) ? p.type[0] : p.type;
	if (type === 'boolean') return true;
	if (type === 'integer' || type === 'number') return Math.max(p.minimum ?? 1, 1);
	if (type === 'array') return [];
	if (type === 'object') return {};
	return type === 'string' ? '' : null;
}

export const allValues = (): Values[] =>
	SETTINGS_INDEX.sections.map((s) => {
		const props = (s.schema as unknown as { properties: Record<string, Prop> }).properties;
		return {
			section: s.section,
			revision: 1,
			restart_required: [],
			fields: Object.fromEntries(
				s.fields.map((f) => [
					f.name,
					{
						value: VALUES[`${s.section}.${f.name}`] ?? valueOf(props[f.name] ?? {}),
						env: f.env,
						read_only: f.read_only,
						restart_required: f.restart_required,
						source: f.read_only ? ('env' as const) : ('db' as const)
					}
				])
			)
		};
	});

const KEY = {
	id: 1,
	name: 'Sonarr on the living room server',
	kind: 'api_key',
	prefix: 'lsk_k1abcdef',
	scopes: ['torznab'],
	status: 'active',
	created_at: 1_790_000_000,
	expires_at: null,
	last_used_at: null,
	revoked_at: null,
	saved_search_id: null
};
const JOB = {
	done: 400,
	eta_s: 120,
	finished_at: null,
	id: 7,
	kind: 'export',
	rate: 20,
	skipped: 100,
	started_at: 1_699_999_000,
	state: 'running',
	total: 1000,
	total_approx: false
};
const COMPANION = {
	added: null,
	available: '5.0.1',
	credentials: ['webui_password'],
	egress: { from: 'saved', setting: { route: 'direct' } },
	failure: null,
	health: 'healthy',
	id: 'qbittorrent',
	installed: '5.0.0',
	interface: 'follows',
	licence: 'GPL-2.0-or-later',
	login: null,
	sign_in_as: null,
	name: 'qBittorrent',
	opt_in: false,
	refusal: null,
	runs: 'lodestar',
	sandbox: { level: 'full', reason: 'landlock' },
	sandbox_confirmed: 'full',
	held: null,
	templates: ['compose']
};
const PACK_RULE = {
	id: 'MW-1',
	on: true,
	version: 1,
	applied: 1,
	pending: null,
	action: 'hide',
	base_action: 'hide',
	base_changed: false
};

/** Answers beyond the settings themselves, one row of each list or more. */
const EXTRA: Record<string, unknown> = {
	getSystem: system(),
	getUpdates: updates(),
	listKeys: { keys: [KEY] },
	listJobs: { jobs: [JOB, { ...JOB, id: 6, state: 'done', eta_s: null }] },
	listCompanions: { companions: [COMPANION] },
	listSources: sourceList(dht, nyaa, prowlarr),
	listWorkers: workerList([worker(1), worker(2, { status: 'offline' })]),
	getFilters: {
		allow: [],
		core: [],
		cs1_entries: 0,
		exceptions: [],
		ip_ranges: 0,
		overrides: [],
		pack_conditions: [],
		packs: [
			{ id: 'malware', on: true, version: 'MW-1@1', changelog: '## MW-1@1', rules: [PACK_RULE] }
		],
		packs_seeded_over_rules: null,
		pending_floor_removals: [],
		pending_pack_versions: [],
		quarantine: 0,
		rules: [],
		subscriptions: [],
		version: 1
	},
	getFilterQueue: { decisions_30d: [], next_cursor: null, quarantine: [] },
	getFilterFixtures: {
		core: [],
		packs: {
			error: null,
			failures: [],
			passes: true,
			precision_failing: 0,
			precision_items: 38,
			rules: [
				{
					pack: 'malware',
					rule: 'MW-1',
					version: 1,
					must_match: 3,
					must_not_match: 3,
					failing: 0,
					gaps: 0,
					direction_disagreements: 0
				}
			]
		}
	},
	getLogCatalog: {
		now: 1_790_000_000,
		events: [
			{
				id: 'pipeline.stored',
				component: 'pipeline',
				level: 'info',
				default_on: true,
				current: true,
				required: false,
				opt_in: null,
				kinds: ['hash', 'name'],
				label_key: 'logs.event.pipeline.stored.label',
				help_key: 'logs.event.pipeline.stored.help',
				rate_per_hour: 1200
			}
		],
		kinds: ['hash', 'name', 'path', 'url', 'query', 'client', 'peer', 'size'].map((kind) => ({
			kind,
			identifying: kind !== 'client' && kind !== 'size',
			opt_in: false,
			default_on: false,
			until: 0,
			outputs: { console: false, file: true, live: true, event_log: false }
		})),
		outputs: [],
		presets: { data: 'private', verbosity: 'normal', temporary: null }
	},
	getLogFiles: {
		files: [
			{
				name: 'lodestar.jsonl',
				size: 4096,
				details: true,
				opt_in: false,
				current: true,
				compressed: false,
				from: '2026-10-31T10:00:00Z',
				to: '2026-10-31T11:00:00Z'
			}
		],
		folder: '/data/logs',
		index_readable: true,
		reason: null,
		state: 'on'
	}
};

/** The ids of every Settings screen, from their registry files. */
export const SCREEN_IDS = readdirSync(FEATURES, { recursive: true, encoding: 'utf8' })
	.filter((f) => f.endsWith('screen.ts'))
	.flatMap((f) =>
		[...readFileSync(join(FEATURES, f), 'utf8').matchAll(/^\s*id: '([a-z-]+)'/gm)].map((m) => m[1]!)
	)
	.sort();

/** Answers what any Settings screen asks for. */
export function mockAllSettings(mock: OpenApiMock) {
	mock.on('getAuthStatus', { logged_in: true, notice_required: false, setup_required: false });
	new SettingsBackend(SETTINGS_INDEX, allValues()).attach(mock as unknown as MockLike);
	const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
	for (const [id, body] of Object.entries(EXTRA)) on(id, body);
}
