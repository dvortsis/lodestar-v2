// Settings → Overview (§10.10.3): what needs attention, and what differs from the default.
// Pure: the screen fetches, this decides. The settings API sends no default *values* (its schema
// has none) but says of each value whether it's the default (`is_default`). A row says where the value
// comes from rather than what the default was.
import type { components } from '$lib/api/schema';
import type { FieldKey, FieldSpec, SectionValues, SettingSource } from '../form/types';

type System = components['schemas']['SystemInfo'];
type NetworkCheck = components['schemas']['NetworkCheck'];
type WorkerList = components['schemas']['WorkerList'];
type Lists = components['schemas']['Subscriptions'];
export type StartFailure = components['schemas']['ClusterStartFailure'];

export interface ChangedRow {
	spec: FieldSpec;
	/** Undefined for a secret: its value is never read here, only whether it is set. */
	value?: unknown;
	secret: boolean;
	source: Exclude<SettingSource, 'default'>;
	env: string | null;
	/** No Settings screen sets it, so its name is no link. */
	unset: boolean;
}

/** Where a setting is, when that isn't the screen of its section: the first that matches its key. */
const PLACE: readonly (readonly [RegExp, string])[] = [
	[/(export|stremio|torznab)_adult$/, 'outputs'],
	[/^preferences\.(first|lang|time)/, 'language'],
	[/^preferences\.short/, 'keyboard'],
	[/^preferences\.group_v/, 'search'],
	[/^(content|preferences)/, 'appearance'],
	[/^watch/, 'import']
];
/** The settings no Settings screen offers: Search's own page has the grouping, nothing the others. */
const NO_CONTROL = /group_v|^logging\.(event_|temporary)/;
/** Settings the server keeps but that do nothing here yet: no row, as nobody can act on one. */
export const UNUSED = /^(content\.stremio_adult|logging\.event_log_errors)$/;

/** The screen that has a setting (or a section): `PLACE`, else `screenOf` its section. */
export const placeOf = (
	key: string,
	screenOf: (section: string) => string | undefined
): string | undefined =>
	PLACE.find(([keys]) => keys.test(key))?.[1] ?? screenOf(key.split('.')[0]!);

export interface ChangedGroup {
	/** The screen's id, or the section's name when no screen shows it. */
	id: string;
	/** Whether `/settings/<id>` exists. */
	linked: boolean;
	rows: ChangedRow[];
}

/** The settings that aren't at their default, grouped by the screen that shows them. */
export function changedFromDefault(
	specOf: (key: FieldKey) => FieldSpec | undefined,
	values: readonly SectionValues[],
	screenOf: (section: string) => string | undefined
): ChangedGroup[] {
	const groups = new Map<string, ChangedGroup>();
	for (const section of values) {
		const clients = section.fields.clients?.value as { id: string; name: string }[] | undefined;
		for (const [name, v] of Object.entries(section.fields)) {
			const spec = specOf(`${section.section}.${name}` as FieldKey);
			if (!spec || UNUSED.test(spec.key) || v.source === 'default' || v.is_default) continue;
			const screen = placeOf(spec.key, screenOf);
			const id = screen ?? section.section;
			let group = groups.get(id);
			if (!group) groups.set(id, (group = { id, linked: screen !== undefined, rows: [] }));
			const secret = spec.writeOnly;
			group.rows.push({
				spec,
				secret,
				source: v.source,
				env: v.env,
				unset: NO_CONTROL.test(spec.key),
				// The default client is saved by its id; the row says its name.
				...(secret
					? {}
					: {
							value:
								(name === 'default_client' && clients?.find((c) => c.id === v.value)?.name) ||
								v.value
						})
			});
		}
	}
	return [...groups.values()];
}

export type AttentionKind =
	| 'rebuild_failed'
	| 'address_pending'
	| 'filesystem'
	| 'unreachable'
	| 'restart'
	| 'errors'
	| 'workers_start_failing'
	| 'workers_offline'
	| 'workers_skewed'
	| 'list_held'
	| 'rebuilding';

export interface Attention {
	kind: AttentionKind;
	severity: 'error' | 'warning' | 'info';
	/**
	 * The Settings screen that fixes it (`/settings/<screen>`), unless `href` says otherwise. None
	 * when no screen does yet: the row has no link.
	 */
	screen?: string;
	/** A page outside Settings (the logs). */
	href?: string;
	count?: number;
	detail?: string;
	/** Why the workers' port couldn't open, and when it's tried next. */
	startFailure?: StartFailure;
}

/** One row per problem the API already reports, most severe first. */
export function needsAttention(
	system: System,
	network?: NetworkCheck,
	screenOf: (section: string) => string | undefined = () => undefined,
	workers?: WorkerList,
	lists?: Pick<Lists, 'connected'>
): Attention[] {
	const out: Attention[] = [];
	const rebuild = system.data_formats.rebuild;
	if (rebuild?.phase === 'failed')
		out.push({ kind: 'rebuild_failed', severity: 'error', screen: 'about' });
	if (system.address_change?.state === 'awaiting_confirmation')
		out.push({ kind: 'address_pending', severity: 'warning', screen: 'network' });
	if (system.data.filesystem_warning)
		out.push({
			kind: 'filesystem',
			severity: 'warning',
			screen: 'about',
			detail: system.data.filesystem_warning
		});
	if (network?.reachable === false)
		out.push({ kind: 'unreachable', severity: 'warning', screen: 'network' });
	// Set only while workers are allowed and their port is being tried again; cleared on recovery or
	// when workers are turned off (X-cluster-start-retry).
	if (workers?.start_failure)
		out.push({
			kind: 'workers_start_failing',
			severity: 'warning',
			screen: 'workers',
			startFailure: workers.start_failure,
			// Where the fix is in config.toml, the row says so; otherwise the logs say why.
			...(USER_FIXES.has(startReason(workers.start_failure)) ? {} : { href: '/logs' })
		});
	// Workers that need a look (WK-16): away, or with a clock off. Only while workers are on: off,
	// none of them can connect and nothing on the Workers screen changes that.
	if (workers?.allowed) {
		// The server's counts (docs/metrics.md): the client never counts the list itself.
		if (workers.offline > 0)
			out.push({
				kind: 'workers_offline',
				severity: 'warning',
				screen: 'workers',
				count: workers.offline
			});
		if (workers.skewed > 0)
			out.push({
				kind: 'workers_skewed',
				severity: 'warning',
				screen: 'workers',
				count: workers.skewed
			});
	}
	if (system.restart_required.length > 0)
		out.push({
			kind: 'restart',
			severity: 'warning',
			// Where the "apply after a restart" line shows: the first changed setting's screen.
			screen: screenOf(system.restart_required[0]!.split('.')[0]!) ?? 'general',
			count: system.restart_required.length
		});
	const errors = system.diagnostics.recent_errors;
	if (errors !== null && errors > 0)
		out.push({
			kind: 'errors',
			severity: 'warning',
			screen: 'logging',
			href: '/logs',
			count: errors
		});
	// A new version of a blocklist the checks held back (§20.13): nothing has stopped, so it comes
	// after what has. One row for all of them; it names the list when there's one.
	const held = lists?.connected.filter((l) => l.held) ?? [];
	if (held.length > 0)
		out.push({
			kind: 'list_held',
			severity: 'warning',
			screen: 'blocklists',
			count: held.length,
			...(held.length === 1 ? { detail: held[0]!.subscription.name } : {})
		});
	if (
		rebuild &&
		(rebuild.phase === 'building' || rebuild.phase === 'finishing' || rebuild.phase === 'swapping')
	)
		out.push({ kind: 'rebuilding', severity: 'info', screen: 'about' });
	const rank = { error: 0, warning: 1, info: 2 } as const;
	return out.sort((a, b) => rank[a.severity] - rank[b.severity]);
}

/** What stopped the workers' port, in plain words: the reason a row names. */
export type StartReason =
	| 'port_in_use'
	| 'address'
	| 'permission'
	| 'port'
	| 'database'
	| 'secrets'
	| 'certificates'
	| 'server';

/** The reasons whose row says what to change; the others link to the logs. */
const USER_FIXES: ReadonlySet<StartReason> = new Set(['port_in_use', 'address', 'permission']);

/** The plain-words reason for a start failure: the kind where it says more, else the step. */
export function startReason(f: StartFailure): StartReason {
	switch (f.step) {
		case 'bind':
			if (f.kind === 'addr_in_use') return 'port_in_use';
			if (f.kind === 'addr_not_available') return 'address';
			if (f.kind === 'permission_denied') return 'permission';
			return 'port';
		case 'store':
		case 'pauses':
			return 'database';
		case 'secrets':
			return 'secrets';
		case 'pki':
			return 'certificates';
		case 'server':
			return 'server';
	}
}

/**
 * When a failed start is tried next, for "Trying again in 2 minutes": whole minutes (rounded up),
 * seconds under a minute, and `null` within 45 s ("shortly"). The wait is never over 5 minutes.
 * Kept here, not `formatRelative`, so the shared format chunk every route loads doesn't change.
 */
export function retryIn(
	nextAt: number,
	now: number
): { value: number; unit: 'minute' | 'second' } | null {
	const delta = nextAt - now;
	if (delta < 45) return null;
	if (delta < 60) return { value: Math.round(delta), unit: 'second' };
	return { value: Math.ceil(delta / 60), unit: 'minute' };
}

/** One row of Start here (§10.10.3): a thing most people set, with where it stands and one action. */
export interface StartRow {
	id: 'client' | 'notifications' | 'updates' | 'backups' | 'password' | `skipped-${string}`;
	/** The screen that holds it (`/settings/<screen>`). Absent for a row that opens the guide. */
	screen?: string;
	/** The user guide's section, opened in a new tab, for a row with no screen yet (backups). */
	guide?: string;
	/** Absent when the settings already read say nothing about it (backups, the password). */
	state?: 'none' | 'set' | 'off' | 'skipped';
	count?: number;
	/** The update mode chosen (`updates.mode`), for the state in words. */
	mode?: string;
	/** Something is already chosen, so the action reads "Open" and not the first-time wording. */
	configured: boolean;
}

/**
 * The guide's backup section: `lodestar backup`, a target on another disk or share, and the
 * restore steps. A fixed address, as the wizard's and Insights' guide links are.
 */
export const BACKUP_GUIDE =
	'https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/03-keep-lodestar-safe.md#37-back-up-and-restore';

const CHANNEL_FIELDS = new Set(['webhook_url', 'discord_url', 'ntfy_url', 'email_host']);

/**
 * The few things most people set, with their state taken from the values the Overview has already
 * read (no request of its own), and one row for each first-run step the user skipped that none of
 * those covers. A row stays once it's done: the list doubles as a summary of the basics.
 */
export function startHere(
	values: readonly SectionValues[],
	skipped: readonly { step: string; screen: string }[]
): StartRow[] {
	const section = (name: string) => values.find((v) => v.section === name)?.fields ?? {};
	const clients = section('integrations')['clients']?.value;
	const clientCount = Array.isArray(clients) ? clients.length : 0;
	const channels = Object.entries(section('notifications')).some(
		([name, v]) => CHANNEL_FIELDS.has(name) && v.source !== 'default'
	);
	const updates = section('updates')['mode'];
	const updatesOff = !updates || updates.source === 'default' || updates.value === 'off';
	const rows: StartRow[] = [
		clientCount > 0
			? { id: 'client', screen: 'integrations', state: 'set', count: clientCount, configured: true }
			: { id: 'client', screen: 'integrations', state: 'none', configured: false },
		{
			id: 'notifications',
			screen: 'notifications',
			state: channels ? 'set' : 'none',
			configured: channels
		},
		{
			id: 'updates',
			screen: 'updates',
			state: updatesOff ? 'off' : 'set',
			configured: !updatesOff,
			...(!updatesOff && typeof updates?.value === 'string' ? { mode: updates.value } : {})
		},
		// No backup schedule in 1.0 (owner-decisions §2.107, item 69): the row opens the guide's
		// command-line backup instead of a screen.
		{ id: 'backups', guide: BACKUP_GUIDE, configured: false },
		{ id: 'password', screen: 'security', configured: true }
	];
	const covered = new Set(rows.flatMap((r) => (r.screen ? [r.screen] : [])));
	for (const s of skipped) {
		if (covered.has(s.screen)) continue;
		covered.add(s.screen);
		rows.push({ id: `skipped-${s.step}`, screen: s.screen, state: 'skipped', configured: false });
	}
	return rows;
}

/**
 * The Settings screen each optional first-run step would have set (the wizard's `STEPS`, copied
 * here so the Overview doesn't pull the wizard's module into the Welcome route's chunks; a test
 * checks the two agree).
 */
export const STEP_SCREEN: Record<string, string> = {
	network: 'network',
	intensity: 'crawler',
	storage: 'storage',
	download: 'integrations',
	packs: 'filters',
	blocklists: 'blocklists',
	updates: 'updates'
};

/** The first-run steps this tab skipped (the wizard's progress, in `sessionStorage`). */
export function skippedSteps(): { step: string; screen: string }[] {
	try {
		const raw: unknown = JSON.parse(sessionStorage.getItem('lodestar.wizard') ?? 'null');
		const skipped = (raw as { skipped?: unknown } | null)?.skipped;
		return (Array.isArray(skipped) ? skipped : []).flatMap((step) =>
			typeof step === 'string' && Object.hasOwn(STEP_SCREEN, step)
				? [{ step, screen: STEP_SCREEN[step]! }]
				: []
		);
	} catch {
		return [];
	}
}
