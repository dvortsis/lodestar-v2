// §10.1 budgets, gzipped. Size only: the preset-app timing step is disabled (`running: false`).
// Route budgets come from the SvelteKit build manifest (scripts/size-entries.mjs), so later
// route chunks never count against the search route.
// The rule for a limit (X-ci-steady): at least 100 B above what CI measures on `main`, because `main`
// moves between a branch's last merge and its CI run. `npm run size:ci` on `main` gives the same
// numbers. A limit with more room keeps it. The two totals ('Search route JS (initial)' and 'Total
// first load') don't follow the rule: they stay as set, and only the runner raises them. Older
// figures in the notes beside a limit are its history.
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { gzipSync } from 'node:zlib';
import { componentIds } from './scripts/event-names.mjs';
import { checkFirstLoad, modulesIn, preloadedJs } from './scripts/first-load.mjs';
import { requireMeasuredJs, routeFiles } from './scripts/size-entries.mjs';
import { moduleMeasurer } from './scripts/size-modules.mjs';

// The limits are gated on the measurement build `npm run size:ci` makes (its rebuild sets a fixed
// version name, with stable chunk names, vite.config.ts). A plain `npm run build` differs by a few
// bytes, so refuse to measure it rather than print numbers CI won't see. The check never rebuilds:
// a size check must not replace the `build/` the caller has. It looks only at the version, so a
// hand-run `LODESTAR_BUILD_VERSION=0000000 vite build` without `LODESTAR_STABLE_NAMES=1` would
// pass it: a guard, not proof.
const MEASURED_VERSION = '0000000'; // LODESTAR_BUILD_VERSION in scripts/size-ci.mjs
const VERSION_FILE = 'build/_app/version.json';
const found = (() => {
	if (!existsSync(VERSION_FILE)) return 'none, no build';
	try {
		return String(JSON.parse(readFileSync(VERSION_FILE, 'utf8')).version);
	} catch {
		return 'unreadable';
	}
})();
if (found !== MEASURED_VERSION) {
	throw new Error(
		`size-limit only measures the build CI gates on (found version ${found}): run \`npm run size:ci\` (a plain build differs by a few bytes).`
	);
}

const search = routeFiles('/search');

// Fonts are committed subsets (scripts/fonts.mjs) served from static/fonts -> build/fonts.
const FONT_DIR = 'build/fonts';
const font = (name) => `${FONT_DIR}/${name}.woff2`;
const firstPaintFonts = [font('atkinson-hyperlegible-next-latin')];
const monoFonts = [font('atkinson-hyperlegible-mono-latin')];

// Favicons are exempt: the head links to them (apple-touch-icon.png) are fetched by the browser
// chrome, not rendered on the page.
// §10.17 brand gate: no brand raster (/brand/**/*.{avif,webp,png}) may be in the first-load set.
// Scenes load lazily with the states that use them; a raster referenced from the html, the search
// route's JS or its CSS would be fetched (or preloaded) on first paint. Throwing here fails
// `npm run size:ci` before any size is measured.
const BRAND_RASTER = /\/brand\/(?!favicons\/)[^"'`\s)]*\.(?:avif|webp|png)/g;
const firstLoad = ['build/index.html', ...search.js, ...search.css].filter((f) => existsSync(f));
const leaks = firstLoad.flatMap((file) =>
	[...new Set(readFileSync(file, 'utf8').match(BRAND_RASTER) ?? [])].map((ref) => `${file}: ${ref}`)
);
if (leaks.length) {
	throw new Error(`Brand rasters in the first-load set (§10.17):\n  ${leaks.join('\n  ')}`);
}

// §10.1: the search route's first load holds only modules it reaches itself (no other route's code,
// no Svelte runtime only another route uses). scripts/first-load.mjs explains the rules.
const strays = checkFirstLoad('/search', search.js);
if (strays.length)
	throw new Error(
		`The search route's first load carries code it doesn't use:\n  ${strays.join('\n  ')}`
	);

// The route table (kit's app.js), budgeted below.
const appEntry = search.js.find((f) => /\/entry\/app\.[^/]*\.js$/.test(f));
// No file on the first load lists JS to preload (scripts/first-load.mjs `routePreloads`): the route
// table's list grew with every route, and a route node's with every chunk its lazy parts use
// (S-search-2's results panel).
const preloaded = search.js.flatMap((f) =>
	preloadedJs(readFileSync(f, 'utf8')).map((js) => `${f}: ${js}`)
);
if (preloaded.length)
	throw new Error(
		`The search route's first load preloads JS it doesn't run yet:\n  ${preloaded.join('\n  ')}`
	);

// uPlot, and the per-worker breakdown (WK-17), which loads only when the server sends `by_worker`.
const stageLazy = [/uplot/i, /charts\/lineOptions/, /WorkerBreakdown/];
const entry = (name, path, limit) => ({ name, path, limit, gzip: true, running: false });

// A route's own JS and CSS is its first view (runner decision, §2.19): static imports, plus dynamic
// imports that run at mount (a route that defers its screen with `import()` would otherwise
// measure as its stub). Chunks loaded only on interaction (opening a dialog or a menu) are left
// out with `onDemand`, a list of regexes on manifest keys: the walk stops at a matching chunk and
// `onDemandOf` measures what it stopped at, so the lazy code is still gated by its own entry.
// Chunks the search route already loads are never walked into, so the entry's dynamic imports
// (every other route's node) are not followed.
const manifest = existsSync('.svelte-kit/output/client/.vite/manifest.json')
	? JSON.parse(readFileSync('.svelte-kit/output/client/.vite/manifest.json', 'utf8'))
	: {};
const keyOf = new Map(Object.entries(manifest).map(([key, chunk]) => [`build/${chunk.file}`, key]));
// The filters flows' door (S-filters-2c): every view that can open a flow reaches it, on demand.
// A walk that reaches it as on demand stops there, so the flows count only in "Filters dialogs"
// and, in the entries that collect what loads later, don't hide modules the view shares with them
// (Banner, Input, Radio). A walk that reaches it as part of a first view walks on, so a view that
// loads the flows at mount counts them, and the guard by "Filters dialogs" names it.
// The send module (S-send) is such a door too: the drawer and /t read the client's name from it
// after mount, and the row menu and `s` load it on a press, so a walk stops at it. It has its own
// entry ("Send to client (on demand)"), and the drawer and /t carry only the small import.
// The listener approval step (X-sec-S6-18b) is one too: it loads only after a connection test names
// a listener, and has its own entry ("Settings listener approval (on demand)").
const listenerStep = [/features\/settings\/screens2\/ListenerApproval\.svelte$/];
const FLOWS_DOOR =
	/features\/(?:(?:filters\/flows-door|detail\/send)\.ts|settings\/screens2\/ListenerApproval\.svelte)$/;
const walk = (route, onDemand, collectOnDemand, beyond = [], byChunk = false) => {
	const mine = routeFiles(route);
	const shared = new Set([...search.js, ...search.css, ...beyond]);
	const seen = new Set();
	const files = new Set();
	const later = new Set();
	// With `byChunk`, `chunk:<its name>` is tested too (as `ownChunk` does), for a shared chunk with
	// no source key. Opt-in: other entries' regexes would otherwise start matching chunks.
	const matches = (key, chunk) =>
		onDemand.some(
			(re) => re.test(key) || (byChunk && !!chunk.name && re.test(`chunk:${chunk.name}`))
		);
	const visit = (key, demanded) => {
		const chunk = manifest[key];
		if (!chunk || shared.has(`build/${chunk.file}`)) return;
		const demand = demanded || matches(key, chunk);
		if (demand && FLOWS_DOOR.test(key)) return;
		const id = `${demand}:${key}`;
		if (seen.has(id)) return;
		seen.add(id);
		(demand ? later : files).add(`build/${chunk.file}`);
		for (const css of chunk.css ?? [])
			if (!shared.has(`build/${css}`)) (demand ? later : files).add(`build/${css}`);
		for (const next of [...(chunk.imports ?? []), ...(chunk.dynamicImports ?? [])])
			visit(next, demand);
	};
	for (const f of mine.js) if (!shared.has(f) && keyOf.has(f)) visit(keyOf.get(f), false);
	for (const f of mine.css) if (!shared.has(f)) files.add(f);
	return collectOnDemand ? [...later].filter((f) => !files.has(f)) : [...files];
};
const own = (route, { onDemand = [], beyond = [], byChunk = false } = {}) =>
	walk(route, onDemand, false, beyond, byChunk);
// A route entry ("… route (own JS + CSS)") is measured by the chunk set `own()` reaches, not by how
// Rolldown split modules among those chunks (X-size-own-modules, runner r14): one JS and one CSS
// stream, the links between chunks dropped and hashed file names normalised
// (scripts/size-modules.mjs). A regroup or rename within the route's chunks no longer moves its
// figure; a regroup that pulls modules into or out of them does, as it changes what downloads.
// `own()` itself still returns the files, for the `beyond` lists and the checks that read them.
// Two measures, then: a route entry's figure is in the stream measure, every other entry's in the
// per-file measure (gzip of each file, summed). §10.1's caps are in the per-file measure; the route
// limits enforce them at the same proportion in the stream measure (runner, 2026-11-23).
if (!existsSync('build/_app/immutable'))
	throw new Error('size-limit: no client build at build/_app/immutable: run `npm run size:ci`');
const byModules = moduleMeasurer({
	outDir: '.svelte-kit/output/size-modules',
	graphFile: '.svelte-kit/output/chunk-graph.json',
	outputFiles: readdirSync('build/_app/immutable', { recursive: true }).map(String),
	root: import.meta.dirname
});
const routeEntry = (name, files, limit) => entry(name, byModules(name, files), limit);
// A lazily imported module (a manifest key), measured the same way: what the search route doesn't
// already load, through static imports and mount-time dynamic imports. A shared chunk has no source
// key, so `onDemand` also tests `chunk:<its name>` (e.g. /^chunk:magnet$/).
// `beyond` lists files the view has already loaded when this chunk loads (e.g. `viewOf(...)`): they
// are left out like the first load's, so the entry measures only what this chunk adds.
const ownChunk = (sourceKey, onDemand = [], collectOnDemand = false, beyond = []) => {
	const shared = new Set([...search.js, ...search.css, ...beyond]);
	const seen = new Set();
	const now = new Set();
	const later = new Set();
	const matches = (key, chunk) =>
		onDemand.some((re) => re.test(key) || (!!chunk.name && re.test(`chunk:${chunk.name}`)));
	const visit = (key, demanded) => {
		const chunk = manifest[key];
		if (!chunk || shared.has(`build/${chunk.file}`)) return;
		const demand = demanded || matches(key, chunk);
		if (demand && key !== sourceKey && FLOWS_DOOR.test(key)) return;
		const id = `${demand}:${key}`;
		if (seen.has(id)) return;
		seen.add(id);
		const into = demand ? later : now;
		into.add(`build/${chunk.file}`);
		for (const css of chunk.css ?? []) if (!shared.has(`build/${css}`)) into.add(`build/${css}`);
		for (const next of [...(chunk.imports ?? []), ...(chunk.dynamicImports ?? [])])
			visit(next, demand);
	};
	visit(sourceKey, false);
	return collectOnDemand ? [...later].filter((f) => !now.has(f)) : [...now];
};
const onDemandOf = (route, onDemand) => walk(route, onDemand, true);
// X-help: a help topic loads its "What's this?" popover after it is shown.
const termHelpLazy = [/ui\/help\/TermHelp\.svelte$/];

// The filters change flows load only through their one door (S-filters-2c): `flows-door.ts`, then
// `flows-root.ts`. Every view that can start a change (Settings → Filters & Safety, a result's More
// menu, the detail drawer and /t) stops there; "Filters dialogs (on demand)" measures what they load.
const filtersDoor = [/features\/filters\/flows-(?:door|root)\.ts$/];

// Detail: the DetailHost module, and the sections that load when scrolled to (or on an error).
const DRAWER = 'src/lib/features/detail/DetailHost.svelte';
// The key commands load after mount (with the key registry and the magnet code), so they are on demand too.
const torrentMissing = [/features\/detail\/MissingTorrent\.svelte$/];
const detailLazy = [
	// X-va-page-frame-a: the page of a torrent that isn't there, loaded only then; own entry below.
	...torrentMissing,
	/features\/detail\/(Contents|ErrorState|TechnicalDetails|ActionsMenu|swarm\/Swarm|parsed\/Parsed|provenance\/Differences|adult\/AdultEnrichment|identified\/Identified|related\/Related)\.svelte$/,
	// Clipboard failure is an interaction, not part of opening the detail view.
	// Its UI and mount runtime remain included in the on-demand budget below.
	/features\/detail\/manual-mount\.ts$/,
	/features\/detail\/magnet\.ts$/,
	/^chunk:magnet$/,
	/features\/detail\/commands\.ts$/,
	// The settings subscription (event client and SSE) starts right after mount, not before paint.
	/features\/detail\/visibility-events\.ts$/,
	// "Block this…" loads the filters flows on the press (S-filters-2c).
	...filtersDoor,
	// The send module (S-send): the download client's name is read after mount, and a press sends.
	// Gated on its own below.
	/features\/detail\/send\.ts$/
];

// Settings: the form engine loads these on demand (its README), so a screen's first view stops at
// them: every control but the toggle and the text input (per type), instant mode, previews, the
// field menu, the ⌘S registration, copy's toast and the confirmation dialog. The section entry uses
// this list; "Settings controls (on demand)" gates what it leaves out.
const settingsOnDemand = [
	/features\/settings\/form\/(Number|Slider|Choice|Secret|Chips|Json)Control\.svelte$/,
	/features\/settings\/form\/(instant|preview|menu|save-key|copy)\.ts$/,
	/features\/settings\/form\/ConfirmDialog\.svelte$/,
	/features\/settings\/form\/(signed-out|kept-restore)\.ts$/,
	/features\/settings\/form\/KeptNote\.svelte$/,
	// Filters & Safety loads its change flows on the first change (S-filters-2c).
	...filtersDoor
];
// The edit chunk (owner, 2026-10-24; docs/decisions/2026-10-30-S-settings-reconcile.md): the save
// pipeline and what it shows load with the first edit, a stored draft or an event. It is gated on
// its own, so "Settings controls (on demand)" keeps measuring only the controls.
// The digest preview (S-insights-3) loads after the Insights & digest screen mounts and fetches on
// a button press, so every first view stops at it; "Insights digest preview (on demand)" gates it.
const insightsDigest = [/features\/insights\/digest\/DigestPreview\.svelte$/];
const settingsEdit = [/features\/settings\/form\/edit\.ts$/];
// The connection screens' parts (S-settings-2b): the controls that stand in for the JSON fallback,
// the per-group test, the Clear usage data panel and the Privacy dialog load once their fields are
// on the page or on an interaction, so a first view stops at them. Gated on their own below.
const settingsConnections = [
	/features\/settings\/screens2\/(GroupTest|ClearUsage|ClientsWidget|ClientSelectWidget|ChannelsWidget|WebhookSecretWidget|Advanced|LoadFailed)\.svelte$/,
	/features\/settings\/screens2\/privacy\.ts$/,
	// The five navigation icons (Language too), loaded after the navigation shows (`Screen.iconLoad`).
	/features\/settings\/screens2\/icons\.ts$/
];
// The server labels, one generated map per section (M-settings-engine-2): a form loads its
// section's map before its fields render, so a first view stops at them. Gated on their own.
const settingsMessages = [/features\/settings\/form\/message-maps\/\w+\.ts$/];
// A section's first view does include the maps its form awaits before any field renders: the
// group headings' and the section's own. A generated screen could be any generated section, so its
// gate counts the group map and the largest of those sections' maps (the worst case, by gzip). A
// hand-built screen names the sections its body shows (`bodyMaps`), so it counts its own and the
// group map. Every other map is left out; a later screen's map is gated the moment it lands.
// "Settings messages (on demand)" and the connection maps' entry measure them all.
const messageKeys = Object.keys(manifest).filter((key) =>
	settingsMessages.some((re) => re.test(key))
);
const mapName = (key) =>
	key
		.split('/')
		.at(-1)
		.replace(/\.(ts|svelte)$/, '');
const gzSize = (key) =>
	gzipSync(readFileSync(`.svelte-kit/output/client/${manifest[key].file}`)).length;
const bodyMaps = {
	AppearanceScreen: ['preferences'],
	KeyboardScreen: ['preferences'],
	LanguageScreen: ['preferences'],
	IntegrationsScreen: ['integrations'],
	NotificationsScreen: ['notifications'],
	InsightsScreen: ['insights'],
	// Security reads no section map: secure cookies is a status line, not an engine field.
	SecurityScreen: [],
	LoggingScreen: ['logging'],
	// Jobs reads no settings section.
	JobsScreen: [],
	// Blocklist subscriptions (S-blocklists) reads none either.
	BlocklistsScreen: [],
	// Sources (SRC-15a) reads none either.
	SourcesScreen: [],
	// Companions (CMP-9a) reads none either.
	CompanionsScreen: [],
	// Outputs (OUT-2) reads `content` with a plain GET, not through the engine.
	OutputsScreen: [],
	// Workers (WK-16) reads none either.
	WorkersScreen: [],
	// Add torrent files (UP-2): its watch part reads `watch`, loaded after the upload part paints.
	UploadScreen: ['watch']
};
// A generated screen can show any section no hand-built body names, so a new section's map joins the
// worst case the moment it lands.
// The outputs' map (S-logs-2b) belongs to Logging's body too: it loads with its outputs part.
const handBuilt = new Set([...Object.values(bodyMaps).flat(), 'logoutput']);
const largestMap = mapName(
	messageKeys
		.filter((key) => mapName(key) !== 'group' && !handBuilt.has(mapName(key)))
		.sort((a, b) => gzSize(b) - gzSize(a))[0]
);
const mapsLeftOut = (keep) =>
	messageKeys
		.filter((key) => mapName(key) !== 'group' && !keep.includes(mapName(key)))
		.map((key) => new RegExp(`${key.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&')}$`));
const settingsMessagesLeftOut = mapsLeftOut([largestMap]);
const settingsLazy = requireMeasuredJs(
	'Settings controls (on demand)',
	onDemandOf('/settings/[section]', settingsOnDemand).filter(
		(f) =>
			!onDemandOf('/settings/[section]', settingsEdit).includes(f) &&
			!onDemandOf('/settings/[section]', settingsMessages).includes(f)
	)
);
// The four connection sections' maps (S-settings-2b) have an entry of their own, so the existing
// maps' entry keeps its limit; the group map stays in the existing one.
const connectionMaps = [
	/features\/settings\/form\/message-maps\/(trackers|integrations|notifications|insights)\.ts$/
];
const connectionMapFiles = onDemandOf('/settings/[section]', connectionMaps);
// Logging's map (S-logs-2) has its own entry too, so the existing maps' entries keep their limits.
// The outputs' labels (S-logs-2b): their own map, loaded with the outputs after Logging's first view.
const loggingOutputMapFiles = onDemandOf('/settings/[section]', [
	/features\/settings\/form\/message-maps\/logoutput\.ts$/
]);
const loggingMapFiles = onDemandOf('/settings/[section]', [
	/features\/settings\/form\/message-maps\/logging\.ts$/
]);
const settingsMessagesLazy = requireMeasuredJs(
	'Settings messages (on demand)',
	onDemandOf('/settings/[section]', settingsMessages).filter(
		(f) =>
			!connectionMapFiles.includes(f) &&
			!loggingMapFiles.includes(f) &&
			!loggingOutputMapFiles.includes(f)
	)
);
const settingsConnectionMaps = requireMeasuredJs(
	'Settings connection messages (on demand)',
	connectionMapFiles
);
const settingsConnectionsLazy = requireMeasuredJs(
	'Settings connection screens (on demand)',
	onDemandOf('/settings/[section]', settingsConnections)
);
const insightsDigestLazy = requireMeasuredJs(
	'Insights digest preview (on demand)',
	onDemandOf('/settings/[section]', insightsDigest)
);
// The /insights print layout (S-insights-3): its markup, theme swap and print.css, loaded after the
// overview mounts; measured beyond the overview's own chunks. Both this entry's figure and the
// chunks it leaves out are in the per-file measure ("Insights overview" itself is in the stream
// measure).
const OVERVIEW = 'src/lib/features/insights/overview/Overview.svelte';
const PRINT = 'src/lib/features/insights/print/PrintReport.svelte';
const insightsPrintLazy = requireMeasuredJs(
	'Insights print layout (on demand)',
	ownChunk(PRINT, [], false, ownChunk(OVERVIEW, [new RegExp(`${PRINT.replaceAll('/', '\\/')}$`)]))
);
// The Overview's privacy banner (S-privacy-banner): mounted only while the overview's `privacy`
// summary is set (something identifying is recorded). The Overview reaches it through
// `door.ts` alone, so its own chunks stop at the door, and with the flag off none of these
// modules load. Turn off now's two Settings → Logging modules load
// on the press, as on /logs; they're gated by "Settings logging parts".
const PRIVACY_DOOR = 'src/lib/features/shell/privacy/door.ts';
const overviewOwn = ownChunk(OVERVIEW, [new RegExp(`${PRIVACY_DOOR.replaceAll('/', '\\/')}$`)]);
const privacyCarried = modulesIn(overviewOwn).filter((id) => /features\/shell\/privacy\//.test(id));
if (privacyCarried.length)
	throw new Error(
		`The Overview loads the privacy banner with the flag off (S-privacy-banner):\n  ${privacyCarried.join('\n  ')}`
	);
const privacyBannerLazy = requireMeasuredJs(
	'Privacy banner (on demand)',
	ownChunk(
		PRIVACY_DOOR,
		[/features\/settings\/logging\/(?:catalog\.svelte|privacy)\.ts$/],
		false,
		overviewOwn
	)
);
const settingsEditLazy = requireMeasuredJs(
	'Settings edit chunk (on demand)',
	onDemandOf('/settings/[section]', settingsEdit)
);
// Settings screens (S-settings-reconcile): the registry (shell/screens.ts) imports every screen.ts
// eagerly. A generated screen's form (`SectionForm`, with the engine) and a hand-built screen's body
// (`load`, named `*Screen.svelte`, e.g. Keyboard's) are dynamic imports made at mount on their own
// kind of screen; a screen's extras (`extra`, General's export) load after the form.
// - "Settings section" is a generated screen's first view: the route, the form and the engine.
// - Each hand-built screen's first view is the route without the form, plus its body: gated against
//   the 45 KB route cap (§10.1), one entry per body, so a later screen is gated the moment it lands.
// - "Settings screen extras (on demand)" gates the extras beyond the section's first view.
const SECTION_FORM = 'src/lib/features/settings/shell/SectionForm.svelte';
// The shell's section form, which a body such as Language & region shows for its fields: gated
// as "Settings section", so a body that loads it on demand stops at it.
const settingsFormChunk = [new RegExp(`${SECTION_FORM.replaceAll('/', '\\/')}$`)];
// Language & region's form: its body loads it at once, so its first view includes it, and its
// extras entry stops at it.
const languageForm = [/features\/settings\/screens2\/LanguageForm\.svelte$/];
const settingsBodies = [/features\/[^/]+\/(?:[^/]+\/)?[A-Z]\w*Screen\.svelte$/];
const settingsExtras = [/features\/settings\/shell\/SettingsExport\.svelte$/];
// What a hand-built body loads only on an interaction: Keyboard's shortcut sheet (opened with ?) and
// its single-key toggle command (S-keys' boot.ts). Gated with the extras.
const settingsBodyInteractions = [/features\/shortcuts\/(ShortcutSheet\.svelte|toggle\.ts)$/];
// Security (M-security-settings): the password confirmation and its lock-out banner load on the
// first risky action, and the navigation icon after the navigation shows, so a first view stops at
// them; gated on their own below. `body.ts` only forwards to the body when Security opens: other
// screens never load it, and Security's first view is measured from the body itself.
const settingsSecurity = [
	/features\/settings\/security\/(PasswordDialog|Lockout)\.svelte$/,
	/features\/settings\/security\/icon\.ts$/
];
const securityLoader = [
	/features\/(?:settings\/(?:security|logging|about|updates|companions|outputs)|filters|jobs|blocklists|sources|upload|workers)\/body\.ts$/
];
// Security part 2 (M-security-settings-2): the key manager, the proxy section and the secret's
// reveal dialog load after the first view; gated on their own below.
const settingsSecurityLater = [/features\/settings\/security\/(Keys|Proxy|Reveal)\.svelte$/];
// About (S-about): the diagnostics block with Report a problem and the licence list load when their
// buttons are pressed, and its navigation icon and purpose line (for the filter) on demand; gated on
// their own below. The parts only load from About's body.
const settingsAboutModules = [/features\/settings\/about\/(icon|about)\.ts$/];
// About → Legal (LEGAL-1): the Legal Notice with its renderer, loaded by "Show the Legal Notice";
// gated on its own below, so About's other parts keep their budget.
const settingsAboutLegal = [/features\/settings\/about\/Legal\.svelte$/];
const settingsAboutParts = [
	/features\/settings\/about\/(Diagnostics|Licences)\.svelte$/,
	...settingsAboutLegal,
	...settingsAboutModules
];
// Updates (S-updates): the release notes and history load after the first view, and its navigation
// icon and purpose line (for the filter) on demand; gated on their own below. They only load from
// Updates' body.
const settingsUpdatesModules = [/features\/settings\/updates\/(icon|about)\.ts$/];
// Advanced loads when its section is opened, and is gated on its own below.
// Companions (CMP-9a): the icon and the purpose line load after the first view, like Updates'.
const settingsCompanionsModules = [/features\/settings\/companions\/icon\.ts$/];
// Companions' dialogs and panels load on the first press that needs them; gated on their own below.
const settingsCompanionsParts = [
	/features\/settings\/companions\/(Added|InstallDialog|RemoveDialog|Credentials|Logs|Templates|Route|Held|Login|OwnLogin|Failure)\.svelte$/
];
// The route editor (X-cmp-egress-ui) is one of those parts with its own entry (runner, §2.26): its
// refusal and restart sentences would crowd the other parts' budget.
const settingsCompanionsRoute = [/features\/settings\/companions\/Route\.svelte$/];
// So are the row's web login and why a start failed (X-sec-S6-05): loaded after the first view, only
// for a row that has one.
const settingsCompanionsLogin = [/features\/settings\/companions\/(Login|Failure)\.svelte$/];
// And Lodestar's own login in place of yours (X-sec-S6-05-b), which opens from its row.
const settingsCompanionsAsk = [/features\/settings\/companions\/OwnLogin\.svelte$/];
// How far a start got, in words (X-cmp-first-start): it loads once a start has failed, for the row, the
// install dialog, Sources' setup and the wizard, so each of those stops at it. Its own entry below.
const companionsStart = [/features\/settings\/companions\/start\.ts$/];
// What the Linux service can't do yet (X-cmp-service-folder) loads only where it's so, the same way.
const companionsService = [/features\/settings\/companions\/service\.ts$/];
const companionsWords = [...companionsStart, ...companionsService];
// Outputs (OUT-2): the icon and purpose line load after the first view, like Companions'; its
// 18+ dialog and Security's key flows (through `key-flows.ts`) load on the first press that needs them.
const settingsOutputsModules = [/features\/settings\/outputs\/icon\.ts$/];
// Workers (WK-16): the icon and purpose line load after the first view, like Companions'.
const settingsWorkersModules = [/features\/workers\/icon\.ts$/];
const settingsOutputsParts = [/features\/settings\/outputs\/(AdultDialog\.svelte|key-flows\.ts)$/];
// Add torrent files (UP-2): the watch part (its form, with the engine) loads in `onMount`, after
// the upload part paints, like Logging's later parts; gated on its own below.
const settingsUploadWatch = [/features\/upload\/WatchFolder\.svelte$/];
const settingsUpdatesAdvanced = [/features\/settings\/updates\/Advanced\.svelte$/];
const settingsUpdatesParts = [
	/features\/settings\/updates\/Releases\.svelte$/,
	...settingsUpdatesAdvanced,
	...settingsUpdatesModules
];
// Logging (S-logs-2): the Verbosity control, the event list and the component levels (loaded when
// their fields are on the page), `parts.ts` (the catalog, the banners and the data kinds, which all
// wait on `GET /logs/catalog`), the privacy requests with their dialogs, and the navigation icon load
// after the first view; gated on their own below. `/logs` loads the privacy requests on Turn off now.
const settingsLogging = [
	/features\/settings\/logging\/(EventList|ComponentLevels|VerbosityWidget)\.svelte$/,
	/features\/settings\/logging\/(privacy|icon|parts)\.ts$/
];
// Logging part 2 (S-logs-2b): the log files with the Danger zone, the preview, and the console
// detail's question load after the first view (or on the first save that needs it).
const settingsLoggingFiles = [
	/features\/settings\/logging\/(LogFiles|Preview|Outputs|Tail)\.svelte$/,
	/features\/settings\/logging\/outputs\.ts$/
];
// The events' plain names and help (S-logs-3): their own chunk, loaded after the event list shows.
// One chunk per component (`logging/event-names/<component>.ts`, scripts/event-names.mjs), so a new
// event grows one small chunk. The loader map `event-names.ts` is in the event list's own chunk.
const settingsLoggingNames = [/features\/settings\/logging\/event-names\/[a-z_]+\.ts$/];
const logsLater = [/features\/settings\/logging\/(privacy|catalog\.svelte)\.ts$/];
// The registry's purpose lines and notices (`Screen.about`, X-settings-registry-slim): one small
// module per registry file, loaded when a generated screen opens (so "Settings section" counts them)
// and when the filter is first used. The overview and a hand-built screen's first view stop at them;
// "Settings screen purposes (on demand)" gates them. Named per registry file on purpose, so no
// other `about.ts` is left out of a first view: a new registry file's `about.ts` joins this list.
const settingsAbout = [/features\/settings\/screens2?\/about\.ts$/];
// The generated screens' navigation icons (X-settings-registry-slim), loaded after the navigation
// shows like the connection screens' (`Screen.iconLoad`); every first view stops at them.
const settingsIcons = [/features\/settings\/screens\/icons\.ts$/];
// Finding a setting (X-settings-find): the index, the results panel, the `/` key and the lazy
// navigation icons load when the box is first focused or the command palette is first searched,
// so every first view stops at them. "Settings find (on demand)" gates them.
const settingsFind = [
	/features\/settings\/shell\/(find|find-keys|find-palette|nav-icons)\.ts$/,
	/features\/settings\/shell\/FindPanel\.svelte$/
];
const settingsFirstView = [
	...settingsOnDemand,
	...settingsIcons,
	...settingsFind,
	...insightsDigest,
	...settingsEdit,
	...settingsConnections,
	...settingsSecurity,
	...settingsSecurityLater,
	...settingsAboutParts,
	...settingsUpdatesParts,
	...settingsCompanionsModules,
	...settingsCompanionsParts,
	...companionsStart,
	...settingsOutputsModules,
	...settingsOutputsParts,
	...settingsWorkersModules,
	...settingsUploadWatch,
	...securityLoader,
	...settingsLogging,
	...settingsLoggingFiles,
	...settingsLoggingNames,
	...settingsMessagesLeftOut,
	...settingsBodies,
	...settingsExtras
];
const RESTART_BANNER = 'src/lib/features/restart/RestartBanner.svelte';
const restartParts = [
	/features\/restart\/(?:ReviewList|RestartDialog|AddressPrompt|RestartingPage)\.svelte$/
];
const settingsSectionView = own('/settings/[section]', { onDemand: settingsFirstView });
const settingsShellView = own('/settings/[section]', {
	onDemand: [...settingsFirstView, ...settingsFormChunk, ...settingsAbout]
});
const settingsIconsLazy = requireMeasuredJs(
	'Settings screen icons (on demand)',
	onDemandOf('/settings/[section]', settingsIcons)
);
const settingsFindLazy = requireMeasuredJs(
	'Settings find (on demand)',
	onDemandOf('/settings/[section]', settingsFind)
);
const settingsAboutLazy = requireMeasuredJs(
	'Settings screen purposes (on demand)',
	onDemandOf('/settings/[section]', settingsAbout)
);
const settingsLoggingMap = requireMeasuredJs(
	'Settings logging messages (on demand)',
	loggingMapFiles
);
const settingsLoggingOutputMap = requireMeasuredJs(
	'Settings logging output messages (on demand)',
	loggingOutputMapFiles
);
const settingsLoggingLazy = requireMeasuredJs(
	'Settings logging parts (on demand)',
	onDemandOf('/settings/[section]', settingsLogging).filter(
		(f) =>
			!onDemandOf('/settings/[section]', settingsOnDemand).includes(f) &&
			!onDemandOf('/settings/[section]', settingsLoggingFiles).includes(f) &&
			!onDemandOf('/settings/[section]', settingsLoggingNames).includes(f)
	)
);
// Each component's chunk is gated on its own (the budgets are in `eventNamesLimits`, below).
const eventNamesComponents = componentIds(
	readFileSync('../crates/lodestar/src/settings/golden/logs_catalog.txt', 'utf8')
);
// Gzipped: measured + max(10%, 300 B), rounded up (X-event-names-split, 2026-11-11), so about three
// new events fit in any chunk. A new component needs a line.
const eventNamesLimits = {
	// runner §2.26, X-gluetun-restart-recover: measured 6460 B with the two network-watch events, + 10%.
	// runner §2.26, X-nightly-off-v1: measured 7.14 kB (size:ci) with the update-channel-moved event.
	// runner §2.26, X-sec-SD-12: measured 7.28 kB with the rollback's credentials event.
	// X-update-outcomes (runner's under-100 B rule, 2026-12-26): 7,300 → 7,355 B, measured 7,343 B: `update.rollback_failed`.
	system: '7420 B',
	// runner §2.26, X-sec-SD-01: measured 1715 B with the old-page sign-in event, rounded up to 64 B.
	// runner §2.26, X-sec-SD-22: measured 1812 B with the full-list event, rounded up to 64 B.
	auth: '1920 B',
	// runner §2.26, X-vpn-bind: measured 1174 B with the bootstrap-name event, rounded up to 64 B.
	// runner §2.26, X-vpn-logs: measured 1364 B with the other-interface event, rounded up to 64 B.
	dht: '1460 B',
	// runner §2.26, X-filter-clock-aside: measured 1801 B with the two filter-clock events, + 10%,
	// rounded up to 64 B.
	// runner §2.26, X-filter-clock-aside-b: measured 2077 B with the relative-date waiting event,
	// + 10%, rounded up to 64 B.
	filters: '2304 B',
	// runner §2.26, X-sec-S8-29-31: measured 2303 B with the file-list event, + 10%, rounded up to 64 B.
	// runner's grant, X-crfix-search-index-b: measured 2759 B with the store-behind-index event, + 32 B.
	// runner's grant, X-index-watermark-guard: measured 2924 B with the index-behind-log event, + 32 B.
	// runner's grant, X-warm-log-events: measured 3146 B with the two index read-ahead events, + 32 B.
	search: '3250 B',
	// runner §2.26, UP-1: measured 704 B, the watch labels.
	// runner §2.26, X-filter03-leftovers-3: measured 926 B with the two watch-folder events, + 300 B,
	// rounded up to 64 B.
	sources: '1280 B',
	// runner §2.26, X-worker-service-log: measured 5785 B with the 18 worker progress events, + 10%.
	// runner §2.26, X-sec-SD-24: measured 6800 B with the four check events, + 10%, rounded up to 64 B.
	workers: '7488 B',
	api: '650 B',
	// X-cmp-home-guard (runner grant, 2026-12-25): 1,160 → 1,164 B, measured 1,164 B: a failed start too.
	// X-cmp-first-start (runner grant, 2026-12-25): 1,164 → 1,254 B, measured 1,242 B: a start that failed.
	companions: '1350 B',
	// runner §2.26, X-tls-root-load-event: measured 1220 B with the two root-load events, + 300 B.
	// X-source-says-listener (runner grant, 2026-12-27: measured + 100 B): 1,520 → 1,653 B, measured 1,553 B: the held-back source event.
	integrations: '1653 B',
	// runner §2.26, X-healthz-count-async: measured 3432 B with the torrents-counted event and the
	// have_fill_failed stage wording, rounded up to 64 B.
	// runner §2.26, X-sec-S8-29-31: measured 3500 B with the file-list event, + 10%, rounded up to 64 B.
	// runner §2.26, X-store02-pipe02-fix: measured 4460 B with four more events, + 100 B.
	// runner's grant, X-sec-PURGE-H4 (2026-12-27): measured 4587 B with the pair-records event, + 100 B.
	pipeline: '4690 B',
	fetch: '680 B'
};
for (const c of Object.keys(eventNamesLimits)) {
	if (!eventNamesComponents.includes(c))
		throw new Error(`size-limit: a budget for the ${c} event names, which no event has any more`);
}
const settingsLoggingNamesLazy = Object.fromEntries(
	eventNamesComponents.map((c) => [
		c,
		requireMeasuredJs(
			`Settings logging event names, ${c} (on demand)`,
			onDemandOf('/settings/[section]', [
				new RegExp(`features/settings/logging/event-names/${c}\\.ts$`)
			])
		)
	])
);
const settingsLoggingFilesLazy = requireMeasuredJs(
	'Settings logging files and preview (on demand)',
	onDemandOf('/settings/[section]', settingsLoggingFiles).filter(
		(f) => !onDemandOf('/settings/[section]', settingsOnDemand).includes(f)
	)
);
const settingsSecurityLazy = requireMeasuredJs('Settings security parts (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => settingsSecurity.some((re) => re.test(key)))
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, settingsShellView)
			)
	)
]);
// Never leave out code a page loads statically: every body or extra the patterns match must be a
// dynamic import only (`load`, `extra`), or its regex would hide first-view code from the gates.
const bodyKeys = Object.keys(manifest).filter((key) => settingsBodies.some((re) => re.test(key)));
const extraKeys = Object.keys(manifest).filter((key) => settingsExtras.some((re) => re.test(key)));
// The registry's lazy purposes and icons (X-settings-registry-slim) are left out the same way.
const registryLazyKeys = Object.keys(manifest).filter((key) =>
	[...settingsAbout, ...settingsIcons].some((re) => re.test(key))
);
const securityBody = /features\/settings\/security\/SecurityScreen\.svelte$/;
const aboutBody = /features\/settings\/about\/AboutScreen\.svelte$/;
const updatesBody = /features\/settings\/updates\/UpdatesScreen\.svelte$/;
// Filters & Safety (S-filters): the review queue loads from its body alone, so its import of the
// body is of code already loaded.
const filtersLater = [
	/features\/filters\/screens\/Queue\.svelte$/,
	// The rules' and packs' names and descriptions, loaded with the screen's first request
	// (X-safety-toggles; it replaces RP-UC's "What each pack hides" door, runner on #469).
	/features\/filters\/screens\/rule-text\.ts$/,
	// The packs list, loaded from the switches (RP-UC).
	/features\/filters\/screens\/Packs\.svelte$/,
	// The per-pack panels, versions and overrides, loaded from the switches (RP-6).
	/features\/filters\/screens\/packs\/PacksScreen\.svelte$/,
	// What accepting pack versions does, inside the change dialog (RP-6).
	/features\/filters\/screens\/packs\/PackImpact\.svelte$/,
	// The pack conditions notice, loaded only when the server reports one.
	/features\/filters\/screens\/PackConditions\.svelte$/,
	// Why an exception doesn't apply, loaded only when the server reports one.
	/features\/filters\/screens\/InactiveExceptions\.svelte$/,
	// The torrents you marked as abuse, loaded on the press.
	/features\/filters\/screens\/Marked\.svelte$/,
	// What marking one also refuses, inside the change dialog.
	/features\/filters\/screens\/SameSizes\.svelte$/,
	// What the core dropped on a source's listing, loaded on the press.
	/features\/filters\/screens\/ListedDrops\.svelte$/
];
const filtersBody = /features\/filters\/screens\/FiltersScreen\.svelte$/;
// Sources' consent and purge dialogs (SRC-15b) load on first use. They share modules with the
// screen, which the bundler keeps in the screen's chunk, so their import of it is of code already
// loaded.
const sourcesLater = [
	/features\/sources\/(?:Consent|Purge)Dialog\.svelte$/,
	/features\/sources\/dialogs-root\.ts$/
];
// The generated settings form (SRC-15c) has its own chunk and entry: most sources never use it.
const sourcesConfig = [/features\/sources\/ConfigDialog\.svelte$/];
// The companion chip (CMP-9b) loads only for a source that waits for a companion, and the install
// flow behind its Set up only when it's pressed: neither is in the first view.
const sourcesCompanion = [/features\/companions\/(?:NeedChip|SetupFlow)\.svelte$/];
// Who listens where a source is refused, and its approval (X-source-says-listener), load only for a
// source that's refused, or once its row is opened.
const sourcesListener = [/features\/sources\/ListenerNote\.svelte$/];
const sourcesAllLater = [
	...sourcesLater,
	...sourcesConfig,
	...sourcesCompanion,
	...sourcesListener
];
const sourcesBody = /features\/sources\/SourcesScreen\.svelte$/;
// Workers (WK-16): a worker's drawer (with its budget form) and the dialogs load on first use, so
// the screen's first view stops at them. They share modules with the screen, which the bundler keeps
// in the screen's chunk, so their import of it is of code already loaded.
const workersLater = [
	/features\/workers\/(?:WorkerDrawer|BudgetForm|AddWorkerDialog|ReleaseDialog|RevokeDialog|PurgeDialog)\.svelte$/
];
const workersBody = /features\/workers\/WorkersScreen\.svelte$/;
const staticHits = Object.entries(manifest).flatMap(([from, chunk]) =>
	(chunk.imports ?? [])
		.filter(
			(key) => bodyKeys.includes(key) || extraKeys.includes(key) || registryLazyKeys.includes(key)
		)
		// Security's later parts load only from its body, so their imports of that body alone are
		// of code already loaded; any other body they import still trips this.
		.filter((key) => !(settingsSecurityLater.some((re) => re.test(from)) && securityBody.test(key)))
		// The same for About's parts: they load from its body, whose chunk holds what they share.
		.filter((key) => !(settingsAboutParts.some((re) => re.test(from)) && aboutBody.test(key)))
		// The same for Updates' parts: they load from its body, whose chunk holds what they share.
		.filter((key) => !(settingsUpdatesParts.some((re) => re.test(from)) && updatesBody.test(key)))
		// And Companions': its dialogs and panels load from its body, whose chunk holds what they share.
		.filter(
			(key) =>
				!(
					settingsCompanionsParts.some((re) => re.test(from)) &&
					/settings\/companions\/CompanionsScreen\.svelte$/.test(key)
				)
		)
		// And Outputs': its parts load from its body.
		.filter(
			(key) =>
				!(
					settingsOutputsParts.some((re) => re.test(from)) &&
					/settings\/outputs\/OutputsScreen\.svelte$/.test(key)
				)
		)
		.filter((key) => !(filtersLater.some((re) => re.test(from)) && filtersBody.test(key)))
		.filter((key) => !(sourcesAllLater.some((re) => re.test(from)) && sourcesBody.test(key)))
		.filter((key) => !(workersLater.some((re) => re.test(from)) && workersBody.test(key)))
		.map((key) => `${from} -> ${key}`)
);
if (staticHits.length)
	throw new Error(
		`Settings: a screen body, extra, purpose or icon module is imported statically, so it isn't on demand:\n  ${staticHits.join('\n  ')}`
	);
// The same for Security's later parts: they load by dynamic import after mount, so nothing may
// import them statically, or their code would leave the first-view gates unmeasured.
const laterKeys = Object.keys(manifest).filter((key) =>
	[...settingsSecurityLater, ...settingsAboutParts, ...settingsUpdatesParts].some((re) =>
		re.test(key)
	)
);
const laterStatic = Object.entries(manifest).flatMap(([from, chunk]) =>
	(chunk.imports ?? []).filter((key) => laterKeys.includes(key)).map((key) => `${from} -> ${key}`)
);
if (laterStatic.length)
	throw new Error(
		`Settings: a Security part loaded on request is imported statically:\n  ${laterStatic.join('\n  ')}`
	);
// Appearance's theme picker (opened with "Browse themes", with themes.json) and its custom theme
// editor (opened from the picker, with the build's theme compiler) load on interaction, so a first
// view stops at them; each has its own entry below.
const APPEARANCE = 'src/lib/features/appearance';
const appearancePicker = [new RegExp(`${APPEARANCE}/ThemePicker\\.svelte$`)];
const appearanceEditor = [new RegExp(`${APPEARANCE}/ThemeEditor\\.svelte$`)];
// The 18+ dialog (Bits UI overlays) and the switch's save load with the first change of Show adult
// content, through the flows' door (X-flows-door-2). The door stops Appearance's first view, so
// these aren't in its stop list: a direct import of either puts it back in the first view, where
// the flows guard below names it.
const appearanceAdult = [
	/features\/filters\/flows-adult\.ts$/,
	/features\/filters\/flows\/AdultConfirmDialog\.svelte$/,
	/features\/filters\/flows\/adult\.svelte\.ts$/,
	// The bundler puts `adult.svelte.ts` in a shared chunk (with no source key) when the change
	// flows' errors share it.
	/^chunk:adult\.svelte$/
];
// Filters & Safety (S-filters): the change dialogs load on the first change, and the review queue
// and the override editor on their own, so its first view stops at them (own entries below).
const filtersDialogs = filtersDoor;
const appearanceLater = [...appearancePicker, ...appearanceEditor];
const settingsHandBuilt = bodyKeys.map((key) => ({
	name: key
		.split('/')
		.at(-1)
		.replace(/\.svelte$/, ''),
	files: requireMeasuredJs(`Settings ${key} (first view)`, [
		...new Set([
			...settingsShellView,
			...ownChunk(
				key,
				[
					...settingsOnDemand,
					...settingsEdit,
					...settingsConnections,
					...settingsSecurity,
					...settingsSecurityLater,
					...settingsAboutParts,
					...settingsUpdatesParts,
					...settingsCompanionsModules,
					...settingsCompanionsParts,
					...companionsStart,
					...settingsOutputsModules,
					...settingsOutputsParts,
					...settingsWorkersModules,
					...settingsUploadWatch,
					...settingsLogging,
					...settingsLoggingFiles,
					...settingsLoggingNames,
					...insightsDigest,
					...mapsLeftOut(bodyMaps[mapName(key)] ?? [largestMap]),
					...settingsBodyInteractions,
					...appearanceLater,
					// Filters' own dialogs and queue stop only Filters' first view.
					...(/FiltersScreen\.svelte$/.test(key) ? [...filtersDialogs, ...filtersLater] : []),
					// How a list's versions read, loaded only when a list has it to show.
					...(/BlocklistsScreen\.svelte$/.test(key)
						? [/features\/blocklists\/ListReading\.svelte$/]
						: []),
					// Sources' dialogs stop only Sources' first view.
					...(/SourcesScreen\.svelte$/.test(key) ? sourcesAllLater : []),
					// And Workers' drawer and dialogs only Workers' first view.
					...(workersBody.test(key) ? workersLater : [])
				],
				false,
				settingsShellView
			)
		])
	])
}));
// What Workers' drawer and dialogs add to its first view (WK-16): the body is loaded when they load.
const workersFirstView =
	settingsHandBuilt.find(({ name }) => name === 'WorkersScreen')?.files ?? [];
const workersLaterLazy = requireMeasuredJs('Workers drawer and dialogs (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => workersLater.some((re) => re.test(key)))
			.flatMap((key) => ownChunk(key, [], false, [...settingsShellView, ...workersFirstView]))
	)
]);
// What Security's later parts add to its first view (the body is loaded when they load).
const securityFirstView =
	settingsHandBuilt.find(({ name }) => name === 'SecurityScreen')?.files ?? [];
const settingsSecurityLaterLazy = requireMeasuredJs(
	'Settings security keys and proxy (on demand)',
	[
		...new Set(
			Object.keys(manifest)
				.filter((key) => settingsSecurityLater.some((re) => re.test(key)))
				.flatMap((key) =>
					ownChunk(key, [...settingsOnDemand, ...settingsEdit, ...settingsSecurity], false, [
						...settingsShellView,
						...securityFirstView
					])
				)
		)
	]
);
// What Add torrent files' watch part adds to its first view (UP-2): the form and the engine.
const uploadFirstView = settingsHandBuilt.find(({ name }) => name === 'UploadScreen')?.files ?? [];
const settingsUploadWatchLazy = requireMeasuredJs('Settings upload watch part (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => settingsUploadWatch.some((re) => re.test(key)))
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit, ...mapsLeftOut(['watch'])], false, [
					...settingsShellView,
					...uploadFirstView
				])
			)
	)
]);
// What About's parts add to its first view (the body is loaded when they load).
const aboutFirstView = settingsHandBuilt.find(({ name }) => name === 'AboutScreen')?.files ?? [];
const settingsAboutPartsLazy = requireMeasuredJs('Settings about parts (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter(
				(key) =>
					settingsAboutParts.some((re) => re.test(key)) &&
					!settingsAboutModules.some((re) => re.test(key)) &&
					!settingsAboutLegal.some((re) => re.test(key))
			)
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, [
					...settingsShellView,
					...aboutFirstView
				])
			)
	)
]);
const settingsAboutLegalLazy = requireMeasuredJs('Settings about Legal Notice (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => settingsAboutLegal.some((re) => re.test(key)))
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, [
					...settingsShellView,
					...aboutFirstView
				])
			)
	)
]);
// The icon and the purpose line load from every Settings page, not from About's body, so what they
// share with About's body is measured here too (beyond the shell only).
const settingsAboutModulesLazy = requireMeasuredJs('Settings about icon and purpose (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => settingsAboutModules.some((re) => re.test(key)))
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, settingsShellView)
			)
	)
]);
// What Updates' release notes and history add to its first view (the body is loaded when they load).
const updatesFirstView =
	settingsHandBuilt.find(({ name }) => name === 'UpdatesScreen')?.files ?? [];
const settingsUpdatesPartsLazy = requireMeasuredJs('Settings updates parts (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter(
				(key) =>
					settingsUpdatesParts.some((re) => re.test(key)) &&
					!settingsUpdatesModules.some((re) => re.test(key)) &&
					!settingsUpdatesAdvanced.some((re) => re.test(key))
			)
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, [
					...settingsShellView,
					...updatesFirstView
				])
			)
	)
]);
// Advanced, opened on demand: what it adds beyond Updates' first view.
const settingsUpdatesAdvancedLazy = requireMeasuredJs('Settings updates advanced (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => settingsUpdatesAdvanced.some((re) => re.test(key)))
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, [
					...settingsShellView,
					...updatesFirstView
				])
			)
	)
]);
// The icon and the purpose line load from every Settings page, so what they share with Updates' body
// is measured here too (beyond the shell only).
const settingsUpdatesModulesLazy = requireMeasuredJs(
	'Settings updates icon and purpose (on demand)',
	[
		...new Set(
			Object.keys(manifest)
				.filter((key) => settingsUpdatesModules.some((re) => re.test(key)))
				.flatMap((key) =>
					ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, settingsShellView)
				)
		)
	]
);
const settingsCompanionsModulesLazy = requireMeasuredJs(
	'Settings companions icon and purpose (on demand)',
	[
		...new Set(
			Object.keys(manifest)
				.filter((key) => settingsCompanionsModules.some((re) => re.test(key)))
				.flatMap((key) =>
					ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, settingsShellView)
				)
		)
	]
);
const settingsWorkersModulesLazy = requireMeasuredJs(
	'Settings workers icon and purpose (on demand)',
	[
		...new Set(
			Object.keys(manifest)
				.filter((key) => settingsWorkersModules.some((re) => re.test(key)))
				.flatMap((key) =>
					ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, settingsShellView)
				)
		)
	]
);
const companionsFirstView =
	settingsHandBuilt.find(({ name }) => name === 'CompanionsScreen')?.files ?? [];
// Both stop at Security's password dialog (the route editor's save), measured in Security's parts.
const companionsPartsOf = (keep, stop = companionsWords) => [
	...new Set(
		Object.keys(manifest)
			.filter(keep)
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit, ...settingsSecurity, ...stop], false, [
					...settingsShellView,
					...companionsFirstView
				])
			)
	)
];
const settingsCompanionsPartsLazy = requireMeasuredJs(
	'Settings companions parts (on demand)',
	companionsPartsOf(
		(key) =>
			settingsCompanionsParts.some((re) => re.test(key)) &&
			!settingsCompanionsRoute.some((re) => re.test(key)) &&
			!settingsCompanionsLogin.some((re) => re.test(key)) &&
			!settingsCompanionsAsk.some((re) => re.test(key))
	)
);
const companionsStartLazy = requireMeasuredJs(
	'Companions start failure (on demand)',
	companionsPartsOf((key) => companionsStart.some((re) => re.test(key)), [])
);
const companionsServiceLazy = requireMeasuredJs(
	'Companions service notice (on demand)',
	companionsPartsOf((key) => companionsService.some((re) => re.test(key)), [])
);
const settingsCompanionsAskLazy = requireMeasuredJs(
	'Settings companions login setting (on demand)',
	companionsPartsOf((key) => settingsCompanionsAsk.some((re) => re.test(key)))
);
const settingsCompanionsLoginLazy = requireMeasuredJs(
	'Settings companions login and failure (on demand)',
	companionsPartsOf((key) => settingsCompanionsLogin.some((re) => re.test(key)))
);
const settingsCompanionsRouteLazy = requireMeasuredJs(
	'Settings companions route editor (on demand)',
	companionsPartsOf((key) => settingsCompanionsRoute.some((re) => re.test(key)))
);
const settingsOutputsModulesLazy = requireMeasuredJs(
	'Settings outputs icon and purpose (on demand)',
	[
		...new Set(
			Object.keys(manifest)
				.filter((key) => settingsOutputsModules.some((re) => re.test(key)))
				.flatMap((key) =>
					ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, settingsShellView)
				)
		)
	]
);
const outputsFirstView =
	settingsHandBuilt.find(({ name }) => name === 'OutputsScreen')?.files ?? [];
const settingsOutputsPartsLazy = requireMeasuredJs('Settings outputs parts (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => settingsOutputsParts.some((re) => re.test(key)))
			.flatMap((key) =>
				ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, [
					...settingsShellView,
					...outputsFirstView
				])
			)
	)
]);
const appearanceBody = bodyKeys.find((key) => key.startsWith(`${APPEARANCE}/`));
const appearanceFirst = appearanceBody
	? ownChunk(
			appearanceBody,
			[...settingsOnDemand, ...settingsEdit, ...settingsMessagesLeftOut, ...appearanceLater],
			false,
			settingsShellView
		)
	: [];
const appearanceKey = (re) => Object.keys(manifest).find((key) => re.test(key));
const pickerKey = appearanceKey(appearancePicker[0]);
const editorKey = appearanceKey(appearanceEditor[0]);
const settingsPickerLazy = requireMeasuredJs(
	'Appearance theme picker (on demand)',
	pickerKey
		? ownChunk(pickerKey, appearanceEditor, false, [...settingsShellView, ...appearanceFirst])
		: []
);
const settingsAdultLazy = requireMeasuredJs('Appearance 18+ dialog (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) =>
				appearanceAdult.some((re) => re.test(key) || re.test(`chunk:${manifest[key].name}`))
			)
			.flatMap((key) => ownChunk(key, [], false, [...settingsShellView, ...appearanceFirst]))
	)
]);
const filtersFirst = settingsHandBuilt.find(({ name }) => name === 'FiltersScreen')?.files ?? [];
const filtersLazy = (res) =>
	requireMeasuredJs(res.name, [
		...new Set(
			Object.keys(manifest)
				.filter((key) => res.keys.some((re) => re.test(key)))
				.flatMap((key) =>
					ownChunk(key, res.stop ?? [], false, [
						...settingsShellView,
						...filtersFirst,
						...appearanceFirst
					])
				)
		)
	]);
// The flows themselves, from their root; the door (one module holding the root's preload list,
// fetched first on the first change from any view) has its own entry below.
const filtersDialogsLazy = filtersLazy({
	name: 'Filters dialogs (on demand)',
	keys: [/features\/filters\/flows-root\.ts$/],
	// Pack impact loads only when an acceptance is previewed; it has its own entry (RP-6).
	stop: [filtersLater[4], filtersLater[8]]
});
const filtersDoorLazy = filtersLazy({
	name: 'Filters flows door (on demand)',
	keys: [/features\/filters\/flows-door\.ts$/],
	// What its loaders import is gated by "Filters dialogs" and "Appearance 18+ dialog"; the wizard's
	// change flow is part of the former.
	stop: [
		/features\/filters\/flows-root\.ts$/,
		...appearanceAdult,
		/features\/filters\/flows\/flow\.svelte\.ts$/
	]
});
const filtersQueueLazy = filtersLazy({
	name: 'Filters review queue (on demand)',
	keys: [filtersLater[0]],
	stop: [...filtersDialogs, filtersLater[9]]
});
const filtersListedLazy = filtersLazy({
	name: 'Filters drops on a listing (on demand)',
	keys: [filtersLater[9]],
	stop: filtersDialogs
});
const filtersRuleTextLazy = filtersLazy({
	name: 'Filters rule names (on demand)',
	keys: [filtersLater[1]],
	stop: filtersDialogs
});
const filtersPacksLazy = filtersLazy({
	name: 'Filters packs list (on demand)',
	keys: [filtersLater[2]],
	stop: [...filtersDialogs, filtersLater[1], filtersLater[3]]
});
const filtersPackPanelsLazy = filtersLazy({
	name: 'Filters pack panels (on demand)',
	keys: [filtersLater[3]],
	stop: [...filtersDialogs, filtersLater[4]]
});
const sourcesDialogsLazy = filtersLazy({
	name: 'Sources dialogs (on demand)',
	keys: sourcesLater,
	stop: [...sourcesConfig, ...sourcesCompanion, ...sourcesListener]
});
// What the settings form adds over the Consent and Purge dialogs: the shared field and dialog
// modules are theirs (the one cost of opening either first), so only the rest is counted here.
const sourcesConfigLazy = (() => {
	const already = new Set(sourcesDialogsLazy);
	return filtersLazy({
		name: 'Sources config dialog (on demand)',
		keys: sourcesConfig,
		stop: [...sourcesLater, ...sourcesCompanion, ...sourcesListener]
	}).filter((f) => !already.has(f));
})();
const sourcesCompanionLazy = filtersLazy({
	name: 'Sources companion chip and setup (on demand)',
	keys: sourcesCompanion,
	stop: [...sourcesLater, ...sourcesConfig, ...sourcesListener, ...companionsWords]
});
const sourcesListenerLazy = filtersLazy({
	name: 'Sources listener and approval (on demand)',
	keys: sourcesListener,
	stop: [...sourcesLater, ...sourcesConfig, ...sourcesCompanion]
});
const filtersPackImpactLazy = filtersLazy({
	name: 'Filters pack impact (on demand)',
	keys: [filtersLater[4]],
	stop: filtersDialogs
});
const filtersMarkedLazy = filtersLazy({
	name: 'Filters marked torrents (on demand)',
	keys: [filtersLater[7], filtersLater[8]],
	stop: filtersDialogs
});
const settingsEditorLazy = requireMeasuredJs(
	'Appearance theme editor (on demand)',
	editorKey ? ownChunk(editorKey, [], false, [...settingsShellView, ...appearanceFirst]) : []
);
const settingsFormFiles = [settingsFormChunk[0], languageForm[0]].flatMap((re) => {
	const key = Object.keys(manifest).find((k) => re.test(k));
	return key ? ownChunk(key, [...settingsOnDemand, ...settingsEdit], false) : [];
});
// The closure stops at the shell's section form and Language & region's form (`settingsFormFiles`):
// both are already counted in their screens' first views, so extras are only what loads after them.
const settingsExtrasLazy = requireMeasuredJs('Settings screen extras (on demand)', [
	...new Set([
		...extraKeys.flatMap((key) =>
			ownChunk(key, [...settingsOnDemand, ...settingsEdit], false, settingsSectionView)
		),
		...bodyKeys.flatMap((key) =>
			ownChunk(
				key,
				[...settingsOnDemand, ...settingsEdit, ...settingsMessages, ...settingsBodyInteractions],
				true,
				settingsFormFiles
			)
		)
	])
]);

// What another route can still add to /search's first load (runner, 2026-10-24):
// - The route table: one import and one dictionary entry per route, about 27 B gzipped. The budget
//   allows 1.26 KB (measured with only / and /search) plus 40 B a route, so a route that adds
//   more fails here.
// - The vendor chunk holds only modules /search reaches (the stray check above), but it is shared,
//   so another route that uses more of those modules' exports keeps them in it. Measured 31.09 KB
//   with S-settings-reconcile (2026-10-30): the Settings form engine and Keyboard's screen use more of
//   the Svelte runtime than any earlier route (30.42 KB with every route before them, 30.81 KB with
//   848e10a0's Settings). The 31.1 KB budget is the ceiling: a route that passes it goes to the owner,
//   and only a new dependency of /search's own raises it, on purpose.
const routeCount = existsSync('.svelte-kit/generated/client-optimized/app.js')
	? (readFileSync('.svelte-kit/generated/client-optimized/app.js', 'utf8')
			.match(/dictionary = (\{[\s\S]*?\});/)?.[1]
			.match(/"\/[^"]*":/g)?.length ?? 0)
	: 0;
const vendor = Object.values(manifest).find((chunk) => chunk.name === 'vendor');

// Search results (S-search-2): the panel, its row and its sheets, loaded on a query or the first
// interaction, plus what it loads with the first results (the row actions, the j/k commands and the
// key registry). Opening a result (the drawer, its commands), copying a magnet and the More menu load
// on demand: the Detail entries gate the first two, and the menu (Bits UI) is the shell's too.
const RESULTS = [
	'src/lib/features/search/results/ResultsPanel.svelte',
	'src/lib/features/search/results/results.css',
	// row.css shares a chunk with Alerts' detail page, so it has no key of its own.
	...Object.keys(manifest).filter((k) =>
		(manifest[k].css ?? []).some((c) => /\/row\.[^/]*\.css$/.test(c))
	)
];
// Table mode, its column chooser and the bulk bar load on demand (S-search-5): their own entries.
const tableOnDemand = [/search\/table\/(ResultsTable|ColumnChooser)\.svelte$/];
const bulkOnDemand = [/search\/bulk\/(BulkBar|RowPick)\.svelte$/, /search\/bulk\/ops\.ts$/];
const recoverOnDemand = [/search\/results\/Recover\.svelte$/];
const indexStateOnDemand = [/search\/results\/IndexState\.svelte$/];
// X-zero-rescue: "Did you mean" and the natural-phrasing chips load for an empty answer only.
const rescueOnDemand = [/search\/results\/Rescue\.svelte$/, /search\/assist\/rescue\.ts$/];
// After a Block applies, the list keeps its place (X-web-polish-1101d): loaded on that press only.
const settleOnDemand = [/search\/results\/settle\.ts$/];
// GS-5: a group's rows and their logic load when a group is first opened ("+N other versions").
const collapseOnDemand = [/search\/collapse\/rows\.ts$/];
// X-alert-noun: the "Create alert from this search" bar loads only with `create-alert` in the URL
// (ResultsPanel mounts it); its loader and the dialog behind it are beyond it.
const alertBarOnDemand = [/features\/alerts\/AlertFromSearchBar\.svelte$/];
const resultsOnDemand = [
	...alertBarOnDemand,
	/features\/detail\//,
	/features\/search\/(live|cards)\//,
	/^chunk:magnet$/,
	/^chunk:Menu$/,
	...filtersDoor,
	...tableOnDemand,
	...bulkOnDemand,
	...recoverOnDemand,
	...indexStateOnDemand,
	...rescueOnDemand,
	...settleOnDemand,
	...collapseOnDemand
];
// What the view has loaded by the time the panel does (runner, 2026-10-24): the first load and the
// bar's lazy part, which a URL with a query engages at once. Not the shell's Chrome: on a pasted
// link it loads only with the first interaction, so the panel really does fetch what they share.
const viewOf = (...parts) => [
	...new Set(parts.flatMap(([key, onDemand]) => ownChunk(key, onDemand)))
];
const engagedSearch = viewOf([
	'src/lib/features/search/query/Live.svelte',
	[/query\/(FilterStrip|SyntaxPopover)\.svelte$/, /features\/search\/assist\//]
]);
// Everything the panel loads once rows show, key registration included: the "beyond" list of the
// entries that load later, so none of them re-counts it.
const resultsLazy = [
	...new Set(RESULTS.flatMap((k) => ownChunk(k, resultsOnDemand, false, engagedSearch)))
];
// The entry itself leaves out the j/k / x registration (X-search-headroom-2): `$lib/keys` and
// `results/commands.ts` are imported after mount and nothing waits on them, as Discover's and the
// Alerts' are (X-discover-headroom). Gated on their own below.
const resultsKeys = [/^chunk:keys$/, /features\/search\/results\/commands\.ts$/];
const resultsFirst = [
	...new Set(
		RESULTS.flatMap((k) => ownChunk(k, [...resultsOnDemand, ...resultsKeys], false, engagedSearch))
	)
];
const resultsKeysLazy = resultsLazy.filter((f) => !resultsFirst.includes(f));
// The search home (X-shell-home, runner r14): the empty state, its own chunk. The page loads it in the
// same Promise.all as the panel and hands it to the panel, so it is in the first frame and every entry
// that loads later counts it as already loaded (`resultsLoaded`). It is not in RESULTS, so it does not
// grow 'Search results (lazy)'; adding it to the "already loaded" lists is a partition fix, and
// 'Search index-state banners' goes back under its limit with no raise.
const homeLazy = [
	...new Set(
		ownChunk('src/lib/features/search/home/Home.svelte', [], false, [
			...engagedSearch,
			...resultsLazy
		])
	)
];
const resultsLoaded = [...resultsLazy, ...homeLazy];
// The facet rail (S-search-2b): its host loads with the results, and the rail with it where the
// rail shows (x-large); below that, on the first Filters press, which also brings the sheet (on
// demand). Measured beyond the engaged view and the results panel it loads with.
const FACETS = [
	'src/lib/features/search/facets/FacetsHost.svelte',
	'src/lib/features/search/facets/FacetRail.svelte'
];
// S-search-recover-ui: "Removing X gives N" and the index-state banners load when /search/state or an
// empty answer needs them, beyond the engaged view and the results panel.
const recoverLazy = [
	...new Set(
		ownChunk('src/lib/features/search/results/Recover.svelte', [], false, [
			...engagedSearch,
			...resultsLoaded
		])
	)
];
const settleLazy = [
	...new Set(
		ownChunk('src/lib/features/search/results/settle.ts', [], false, [
			...engagedSearch,
			...resultsLoaded
		])
	)
];
const rescueLazy = [
	...new Set(
		ownChunk('src/lib/features/search/results/Rescue.svelte', [], false, [
			...engagedSearch,
			...resultsLoaded
		])
	)
];
const indexStateLazy = [
	...new Set(
		ownChunk('src/lib/features/search/results/IndexState.svelte', [], false, [
			...engagedSearch,
			...resultsLoaded
		])
	)
];
const facetsOnDemand = [/ui\/overlays\/Sheet\.svelte$/];
const facetsLazy = [
	...new Set(
		FACETS.flatMap((k) => ownChunk(k, facetsOnDemand, false, [...engagedSearch, ...resultsLoaded]))
	)
];
// The results toolbar (S-search-3): loads with the results and shows once there is a query.
// Save search's dialog (the alerts', with Bits UI's overlay code) loads on the first press, through
// save-dialog.ts: the dialog's preload list (~30 files, ~290 B gzip) rides in that forwarder, not in
// the toolbar (X-alert-search-headroom). Import the dialog only through it.
const TOOLBAR = [
	'src/lib/features/search/toolbar/ResultsToolbar.svelte',
	'src/lib/features/search/toolbar/toolbar.css'
];
const saveLoader = [/features\/search\/toolbar\/save-dialog\.ts$/];
const toolbarOnDemand = [/features\/alerts\/SaveSearchDialog\.svelte$/, ...saveLoader];
const toolbarLazy = [
	...new Set(
		TOOLBAR.flatMap((k) =>
			ownChunk(k, toolbarOnDemand, false, [...engagedSearch, ...resultsLoaded])
		)
	)
];

// Table mode (S-search-5): the table with its row and header code; the column chooser loads on its
// first open. The bulk bar loads with the first selected row. Both beyond the results panel.
// GS-5: the rows under an open group, beyond the results panel that opens them.
const collapseLazy = [
	...new Set(
		ownChunk('src/lib/features/search/collapse/rows.ts', [], false, [
			...engagedSearch,
			...resultsLoaded
		])
	)
];
const tableLazy = [
	...new Set(
		ownChunk(
			'src/lib/features/search/table/ResultsTable.svelte',
			[/search\/table\/ColumnChooser\.svelte$/],
			false,
			[...engagedSearch, ...resultsLoaded]
		)
	)
];
const chooserLazy = [
	...new Set(
		ownChunk('src/lib/features/search/table/ColumnChooser.svelte', [], false, [
			...engagedSearch,
			...resultsLoaded,
			...tableLazy
		])
	)
];
const pickLazy = [
	...new Set(
		ownChunk('src/lib/features/search/bulk/RowPick.svelte', [], false, [
			...engagedSearch,
			...resultsLoaded
		])
	)
];
const bulkLazy = [
	...new Set(
		ownChunk('src/lib/features/search/bulk/BulkBar.svelte', [/^chunk:magnet$/], false, [
			...engagedSearch,
			...resultsLoaded
		])
	)
];

// Search assist (S-search-4): autocomplete loads on the bar's first focus or keystroke (with the
// recent-query store and its stylesheet); the natural-phrasing preview and the Builder (with its
// selects and inputs) load on their buttons. Each is measured beyond the view it loads into.
const ASSIST = [
	'src/lib/features/search/assist/Assist.svelte',
	'src/lib/features/search/assist/recent.ts',
	'src/lib/features/search/assist/assist.css'
];
const assistLazy = [...new Set(ASSIST.flatMap((k) => ownChunk(k, [], false, engagedSearch)))];
const naturalLazy = ownChunk('src/lib/features/search/assist/Natural.svelte', [], false, [
	...engagedSearch,
	...assistLazy
]);
const builderLazy = ownChunk('src/lib/features/search/assist/Builder.svelte', [], false, [
	...engagedSearch,
	...assistLazy
]);

// The live banner (S-search-6) loads once the results are ready; Cards loads when the density is
// Cards. Each is measured beyond the views it loads into.
const liveLazy = [
	...new Set(
		[
			'src/lib/features/search/live/live.svelte.ts',
			'src/lib/features/search/live/LiveHost.svelte'
		].flatMap((k) => ownChunk(k, [], false, [...engagedSearch, ...resultsLoaded]))
	)
];
const cardsLazy = [
	...new Set(
		[
			'src/lib/features/search/live/extras.ts',
			'src/lib/features/search/cards/CardList.svelte',
			'src/lib/features/search/cards/Card.svelte',
			'src/lib/features/search/cards/cards.ts',
			'src/lib/features/search/cards/cards.css'
		].flatMap((k) => ownChunk(k, [], false, [...engagedSearch, ...resultsLoaded]))
	)
];

// Never pass by measuring nothing: a renamed or moved file must fail here, not drop the entry.
if (Object.keys(manifest).length && !resultsLazy.some((f) => f.endsWith('.js')))
	throw new Error('Search results (lazy): no chunk found for ResultsPanel.svelte in the manifest');
if (Object.keys(manifest).length && !facetsLazy.some((f) => f.endsWith('.js')))
	throw new Error('Facet rail (lazy): no chunk found for the facet rail in the manifest');
for (const [name, files] of [
	['Search assist', assistLazy],
	['Natural phrasing', naturalLazy],
	['Builder', builderLazy]
])
	if (Object.keys(manifest).length && !files.some((f) => f.endsWith('.js')))
		throw new Error(`${name} (on demand): no chunk found in the manifest`);
if (Object.keys(manifest).length && !toolbarLazy.some((f) => f.endsWith('.js')))
	throw new Error('Results toolbar (lazy): no chunk found for the toolbar in the manifest');

// The first-run wizard (S-wizard): its steps load when they open (`WizardPage` LOADERS).
// `LiveCounts` loads with the steps after "How it works" (WizardPage), so it is measured with them.
const wizardSteps = [/features\/wizard\/(\w+Step|LiveCounts)\.svelte$/];
// The blocklist step (S-blocklists) lives in its feature and has its own entry below, so the
// wizard steps' limit is not raised for it.
const blocklistStep = [/features\/blocklists\/WizardStep\.svelte$/];
// The question before the first crawl (X-setup-vpn-first), and why a VPN that's gone holds it: loaded
// only when the server says so. Own entry below.
const vpnQuestion = [/features\/wizard\/VpnQuestion\.svelte$/, /features\/wizard\/hold\.ts$/];
const wizardFirst = own('/welcome', {
	onDemand: [...wizardSteps, ...blocklistStep, ...vpnQuestion]
});
const vpnQuestionLazy = requireMeasuredJs(
	'First-crawl question (on demand)',
	Object.keys(manifest)
		.filter((key) => vpnQuestion.some((re) => re.test(key)))
		.flatMap((key) =>
			ownChunk(key, [/restart\/RestartingPage\.svelte$/, ...settingsMessages], false, wizardFirst)
		)
);
// A step is measured from its own module, beyond the first view, and stops at the engine's lazy
// parts (controls, previews, the edit chunk, the section maps), which "Settings controls (on
// demand)", "Settings edit chunk (on demand)" and "Settings messages (on demand)" gate already.
const wizardLazy = requireMeasuredJs('Wizard steps (on demand)', [
	...new Set(
		Object.keys(manifest)
			.filter((key) => wizardSteps.some((re) => re.test(key)))
			.flatMap((key) =>
				ownChunk(
					key,
					[
						...settingsOnDemand,
						...settingsEdit,
						...settingsMessages,
						...listenerStep,
						...companionsWords
					],
					false,
					wizardFirst
				)
			)
	)
]);

const blocklistStepLazy = requireMeasuredJs(
	'Blocklist wizard step (on demand)',
	Object.keys(manifest)
		.filter((key) => blocklistStep.some((re) => re.test(key)))
		.flatMap((key) =>
			ownChunk(key, [...settingsOnDemand, ...settingsEdit, ...settingsMessages], false, wizardFirst)
		)
);

// Alerts: the save and delete dialogs load when one is opened, and bring Bits UI's overlay code.
const alertDialogs = [/features\/alerts\/(SaveSearch|DeleteAlert)Dialog\.svelte$/];
// Both pages' keys (the list's New alert, the alert page's j/k) and the key registry load after
// mount, as Detail's commands do (X-alert-search-headroom moved the list's there too). An exception
// to "mount-time imports count" above: key registration is not part of what the page shows, so it
// is gated on its own below ("Alerts key commands (on demand)").
const alertCommands = [/features\/alerts\/commands\.ts$/];
// X-va-page-frame-a: the page of an alert that's gone, loaded only then; own entry below.
const alertMissing = [/features\/alerts\/MissingAlert\.svelte$/];
const alertOnDemand = [...alertDialogs, ...alertCommands, ...alertMissing];
// Keep these routes apart from shared churn (X-alert-search-headroom): build links with
// `$lib/shell/density` (not `$lib/shell/nav`, which carries the destination table and its labels),
// register keys from commands.ts after mount (not `$lib/keys` in a page), and load dialogs through
// `import()`. The check below fails the build's size step if one of them comes back.
const alertsView = own('/alerts', { onDemand: alertOnDemand });
const alertView = own('/alerts/[id]', { onDemand: alertOnDemand });
const NAV = /^src\/lib\/shell\/nav\.ts$/;
const KEYS = /^src\/lib\/keys\//;
const SETTINGS = /^src\/lib\/features\/settings\//;
const carried = [
	// The results panel registers j/k with its first rows, so it carries the key registry.
	['Search results (lazy)', resultsLazy, [NAV, SETTINGS]],
	['Results toolbar (lazy)', toolbarLazy, [NAV, KEYS, SETTINGS]],
	['Alerts route', alertsView, [NAV, KEYS, SETTINGS]],
	['Alert route', alertView, [NAV, KEYS, SETTINGS]]
].flatMap(([name, files, banned]) =>
	modulesIn(files)
		.filter((id) => banned.some((re) => re.test(id)))
		.map((id) => `${name}: ${id}`)
);
if (carried.length)
	throw new Error(
		`A view carries shared code it should load later or not at all (X-alert-search-headroom):\n  ${carried.join('\n  ')}`
	);
// The views that open "Block this…" or a filters change carry none of the flows (S-filters-2c),
// nor do Appearance (its 18+ confirmation) or the wizard (its pack step) (X-flows-door-2): they load
// through `flows-door.ts` alone. The dev showcase at /dev/filters-flows imports the flows directly;
// it's linked into test builds only (scripts/dev-routes.mjs), never into this production build.
// A static import of `flows/**`, or a second dynamic root that makes the bundler regroup the flows
// with a first view, fails here before measuring.
const drawerView = ownChunk(DRAWER, detailLazy);
const torrentView = own('/t/[hash]', { onDemand: detailLazy });
// ENR-8: the adult-enrichment section loads only when the API sent it (admin, Show adult content on),
// so it has its own entry below and is left out of "Detail sections (on demand)".
const adultSection = ownChunk('src/lib/features/detail/adult/AdultEnrichment.svelte', [], false, [
	...drawerView,
	...torrentView
]);
// ENR-13: the "Identified as" section loads only when the API sent `identified_as`; own entry, as above.
// The shared Menu chunk (bits-ui) is loaded on demand by the results' row menu too, so the detail
// entries leave it out and "Detail actions menu" counts only ActionsMenu's own chunk.
// ActionsMenu's own chunk and its icons: the chunks every other detail section shares are left out.
const actionsOwn = [/^chunk:(?:Menu|vendor|runtime|Button|model\.svelte|dots-three-bold)$/];
const actionsMenu = ownChunk(
	'src/lib/features/detail/ActionsMenu.svelte',
	actionsOwn,
	false,
	engagedSearch
);
// The shared Menu (bits-ui) loads on demand for the results' row menu too, so "Detail sections"
// leaves its chunks out, by the chunk names the build gives them (the Menu, bits-ui's index-client,
// scroll-lock and the popper/floating-layer pieces).
// X-detail-depth (runner r14): the growth 38.82 → 47.49 KB is the Swarm chunk 3.8 KB + 0.6 KB CSS,
// Technical details 1.5 KB + its CSS and the tracker "checked" time (RelativeTime) 0.9 KB; all load
// when a section opens. Review round: +47 B for the Swarm "never scraped" and has-data branches; the
// actions menu 0.68 → 0.79 KB for the "Set up a download client…" item and the pre-load ArrowDown
// handler. /t gives back its raise: 22.21 → 22.04 KB (the inline hint is gone).
const MENU_CHUNKS = new Set([
	'Menu',
	'index-client',
	'scroll-lock',
	'popper-layer-force-mount',
	'floating-layer-anchor'
]);
const menuOnly = Object.values(manifest)
	.filter((c) => MENU_CHUNKS.has(c.name))
	.map((c) => `build/${c.file}`);
const identifiedSection = ownChunk(
	'src/lib/features/detail/identified/Identified.svelte',
	[],
	false,
	[...drawerView, ...torrentView]
);
// GS-4: the Related section loads when it scrolls near (at once on /t); own entry, as above.
const relatedSection = ownChunk('src/lib/features/detail/related/Related.svelte', [], false, [
	...drawerView,
	...torrentView
]);
const FLOWS = /^src\/lib\/features\/filters\/flows(?:\/|-(?:root|adult)\.ts$)/;
const flowsCarried = [
	['Settings FiltersScreen (first view)', filtersFirst],
	[
		'Settings AppearanceScreen (first view)',
		settingsHandBuilt.find(({ name }) => name === 'AppearanceScreen')?.files ?? []
	],
	['Welcome route', wizardFirst],
	['Wizard steps (on demand)', wizardLazy],
	['Blocklist wizard step (on demand)', blocklistStepLazy],
	['Search results (lazy)', resultsLazy],
	['Detail drawer', drawerView],
	['/t/[hash] route', torrentView]
].flatMap(([name, files]) =>
	modulesIn(files)
		.filter((id) => FLOWS.test(id))
		.map((id) => `${name}: ${id}`)
);
if (flowsCarried.length)
	throw new Error(
		`A view carries the filters flows; load them through features/filters/flows-door.ts only (S-filters-2c):\n  ${flowsCarried.join('\n  ')}`
	);

// X-sec-SD-01 (runner §2.26): the API client sends the page's own value with every request and tries
// a refused one once more, and Insights' downloads ask for a ticket. 28 limits below went up for it:
// the search route by 64 B, the others by at most 522 B. The table of old, measured and new is in
// `docs/decisions/2026-12-22-X-sec-SD-01.md`.
export default [
	// X-zero-rescue (runner §2.26): 45,000 → 45,056 B, measured 45,002 B (+2 B), rounded up to 64 B: the bar reports the caret to the error line while its suggestions are open.
	// X-search-style-retry (runner, 2026-12-24): 45,120 → 44,800 B, measured 44,780 B: Vite 8.4.5's bundler.
	// X-search-route-room (runner, 2026-12-25): 44,800 → 43,117 B, measured 42,867 B. The 250 B over the measure are on
	// purpose, here and in "Total first load": room for the fixes 1.0 still needs. Don't lower it to the measured size.
	// X-va-search-bar-open (runner grant, 2026-12-25): 43,117 → 43,649 B, measured 43,399 B, the same room again: Builder and
	// Natural phrasing are in the first paint, and the bar says when a part can't load.
	entry('Search route JS (initial)', search.js, '43649 B'),
	// LEGAL-1 (runner §2.26): +64 B for the Legal Notice's box and its token (measured 19.67 KB on
	// the tree with main merged, residue 16 B, rounded up to 64 B). Still under the §10.1 20 KB.
	// X-results-drawer-adaptive (runner §2.26): +2 B for --results-min-width-drawer (19,722 B).
	// X-page-frame (runner §2.26): 19.73 → 19.79 KB, measured 19,783 B: the frame's gutters and caps
	// (large:px-6, large:py-6, print:p-0, max-w-7xl) and the h1's one class string.
	// X-grid-two-col-large (runner §2.26): 19.79 → 19.80 KB, measured 19,792 B: the large: grid utilities
	// (grid-cols-2, col-span-2, gap-x-4) of three label | value lists; +9 B over main.
	// runner §2.26 (X-hidden-count): 19.80 → 19.82 KB, measured 19,816 B: the 44 px touch target on
	// "N hidden by filters · Show" (pointer-coarse padding, negative margin, min-height reset).
	// X-shell-pill-width (runner §2.26, 2026-12-06Z): 19,820 → 19,824 B measured (+4 B): the stand-in pill's
	// reserved width (CLS margin, B-9).
	// X-first-view-headroom: 19,824 → 15,179 B, measured 15,179 B (-4,645 B): the global sheet no longer
	// carries the daisyUI components nothing uses (`exclude` in app.css).
	entry('CSS', search.css, '15179 B'),
	// X-first-view-headroom: the Toaster is the shell's lazy chunk (Chrome fetches it right after
	// mount, outside the first-view JS), so it had no entry. What it brings beyond Search's first
	// view: measured 5,955 B (its icons and messages included); limit measured + 2%.
	// X-toast-over-dialog: presses on a toast keep what's under it open: limit = measured (+26 B).
	entry(
		'Toaster (on demand)',
		requireMeasuredJs('Toaster (on demand)', ownChunk('src/lib/ui/feedback/Toaster.svelte')),
		'6200 B'
	),
	...(appEntry
		? [entry('Route table (app.js)', [appEntry], `${(1.26 + 0.04 * routeCount).toFixed(2)} KB`)]
		: []),
	...(vendor ? [entry('Search vendor chunk', [`build/${vendor.file}`], '31.1 KB')] : []),
	// Total first load: html + search JS + CSS + the Latin font (fetched at first layout, not preloaded).
	// X-search-style-retry (runner, 2026-12-24): §10.1's budget stays 100 KB; the gate is at the measured
	// size, rounded up to 64 B, so that what is saved isn't lost unseen. X-va-theme-gates (runner,
	// 2026-12-25): measured 81,744 B with the disabled controls' rules and a visible field border.
	// X-va-page-frame (runner grant, 2026-12-25): 81,792 → 81,857 B, measured 81,845 B: the centred frame, and a title per page.
	// X-search-route-room (runner, 2026-12-25): 81,857 → 80,179 B, measured 79,929 B, with 250 B of room on purpose.
	// X-va-search-bar-open (runner grant, 2026-12-25): 80,179 → 80,729 B, measured 80,479 B, the same room again.
	entry(
		'Total first load',
		['build/index.html', ...search.js, ...search.css, ...firstPaintFonts],
		// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 80,729 → 80,780 B, measured 80,768 B: selected text's colours and touch links.
		'80780 B'
	),
	// Latin subset of Atkinson Hyperlegible Next, fetched at first layout; a preload costs LCP (§10.1).
	entry('Fonts on first paint', firstPaintFonts, '35 KB'),
	// Mono loads lazily and is never preloaded (§10.1).
	entry('Mono font (lazy)', monoFonts, '25 KB'),
	// Route budgets (runner decision, owner's §10.1 headroom rules): each route's own JS + CSS.
	// X-size-own-modules (runner r14): the route entries (`routeEntry`) are measured by module set,
	// one gzip stream per kind without the links between chunks, so every figure fell by 15-30% with
	// no code change (docs/decisions/2026-11-23-X-size-own-modules.md). The limits that sat at their
	// measure were re-set to the new measure rounded up to 0.01 KB: Compare 31.79 → 22.88, Alert
	// 46 → 35.03, Settings section 45.7 → 32.44, /t/[hash] 22.04 → 15.48, Insights stage pages
	// 41.12 → 30.85, Insights overview 65.03 → 48.3, Welcome 16.5 → 12.08. Discover, Logs, Alerts
	// and Settings overview keep their headroom in proportion (runner, 2026-11-23): new limit = new
	// measure + (old limit − old measure) × new measure ÷ old measure, rounded up: Discover 43 →
	// 35.35, Logs 39.6 → 33.63, Alerts 26.3 → 19.04, Settings overview 45 → 31.8. Older numbers in
	// the comments below are in the old (per-file) measure.
	// Measured 25.96 KB with its lazy chunks (the screen, both layouts, labels, formatters, and the
	// Svelte runtime only this route uses since #132 moved it out of /search's first load); 28.06 KB
	// after #139 and #154 regrouped the shared chunks it pulls in (Button, Badge, transitions,
	// messages). Limit: measured + 10%.
	// X-help (runner §2.26, ruling up to +96 B on a first load, limits at measured, rounded up to the 0.01 KB step):
	// each screen's Help link (an anchor, its own "Help" message and `resolve('/help')`) adds 61 to 94 B
	// to the route entries below and 76 B to every Settings first view (the shell's link). Search has no
	// link in its header (+45 B: the route table's two new routes). The routes /help and /help/[slug]
	// have entries of their own.
	// runner §2.26, X-detail-depth-compare: the "Differences only" switch, its count line and the
	// equality check (measured 31,790 B; the four messages in both languages are most of it).
	// X-crfix-integrations (runner, 2026-12-05Z): 22.92 → 22.96 KB, measured 22,959 B (+40 B): Copy's
	// `isMagnet` check and the "no link" toast (detail_magnet_unavailable, en and zh) for a torrent
	// whose server magnet is empty.
	// X-alert-noun (runner grant, 2026-12-05): 22.96 KB → 22,967 B, measured 22,967 B (+7 B): the messages index grows by this slice's new keys.
	// X-va-small-marks (runner grant, 2026-12-25): 23,296 → 23,398 B, measured 23,386 B: a mark on every row that
	// differs, and "Show all" over a long file list.
	// X-va-page-frame (runner grant, 2026-12-25): 23,398 → 23,455 B, measured 23,443 B: the centred frame, the header and its title.
	// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 23,455 → 23,494 B, measured 23,482 B: one Chinese name, and grouped small numbers.
	routeEntry('Compare route (own JS + CSS)', own('/compare'), '23590 B'),
	// X-help: the help landing (topics, term list, search box) and a topic (its text, the term popover
	// and, on "Something's wrong", the logs and report sections): lazy routes, outside the Search budget.
	// The popover ("What's this?", Bits UI) loads after the topic is shown: its own entry.
	// X-help-terms (runner §2.26, 2026-12-11Z): 12.92 → 13.26 KB, measured 13,256 B (+336 B): /help now
	// imports the nine terms no topic uses from their own module (index-terms.ts), so the popover
	// carries only the terms a topic shows (popover measured 34,922 B, −1.1 KB), plus two new terms.
	// X-search-style-retry (runner §2.26): 13,260 → 13,276 B, as measured (+16 B): Vite 8.4.5's chunks.
	routeEntry('Help route (own JS + CSS)', own('/help'), '13276 B'),
	routeEntry(
		'Help topic route (own JS + CSS)',
		own('/help/[slug]', { onDemand: termHelpLazy }),
		'12480 B'
	),
	entry('Help term popover (on demand)', onDemandOf('/help/[slug]', termHelpLazy), '36.05 KB'),
	// Measured 42.8 KB: over the 15 KB target because the screen is a virtualised list (12 KB with
	// the Svelte runtime only lazy routes use), an 11 KB page with both languages' messages, the key
	// registry, the API client and the formatters. Limit: the §10.1 cap for route JS.
	// runner §2.26, X-illustrations: §10.19 requires illustrations off for the toggle and Save-Data; the
	// StateScene check costs ~80 B on this route.
	// runner §2.26, X-discover-headroom: measured 42.4 KB after the keys moved on demand.
	// runner §2.26, X-discover-adult-arrival-scroll: limit 35.35 → 35.366 KB (+16 B), the measured
	// size (35349 → 35366 B, +17 B): the tab strip keeps a user's scroll when the Adult tab arrives.
	// Don't import the key registry (`$lib/keys`) or `./commands` statically; j/k register after mount.
	routeEntry(
		'Discover route (own JS + CSS)',
		own('/discover', {
			onDemand: [/^chunk:keys$/, /features\/discover\/commands\.ts$/],
			byChunk: true
		}),
		// X-va-results-list (runner grant, 2026-12-23): 35,712 → 37,028 B, measured 37,028 B (+1,316 B): the page
		// scrolls the list, the shared row's fixes, and "Load more" in one column, which hands its focus on.
		// X-va-results-list-b (runner grant, 2026-12-23): 37,028 → 37,059 B, measured 37,059 B (+31 B): the shared row's hover
		// tint, and hover actions clear of its facts.
		// X-va-table-end (runner's under-100 B rule, 2026-12-24): 37,059 → 37,143 B, measured 37,143 B (+84 B): the shared
		// row's rule in forced colours, and a title a feature can set out its own way.
		// X-discover-restart-note (runner grant, 2026-12-26): 37,143 → 37,367 B, measured 37,355 B (+226 B): a list that starts over brings
		// the reader and the focus to its line, and the line goes with the next page.
		// X-va-large-text (2026-12-26): 37,367 → 37,379 B, measured 37,367 B: a list starts over by itself once.
		// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 37,379 → 37,423 B, measured 37,411 B: the shared row's icon buttons and the room kept for them, and the cards.
		// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 37,423 → 37,447 B, measured 37,435 B: contractions and grouped small numbers.
		// X-setup-vpn-first (runner grant, 2026-12-27: measured + 100 B): 37,540 → 37,801 B, measured 37,701 B: an empty page says that crawling waits for the answer.
		'37801 B'
	),
	// Logs (S-logs-1): the live log's own JS + CSS, with the virtual list, the stream client and
	// both languages' messages. Limit = measured + 10% (measured 35.97 KB).
	// Turn off now's privacy requests (S-logs-2) load on the click: gated with Logging's parts.
	routeEntry('Logs route (own JS + CSS)', own('/logs', { onDemand: logsLater }), '33.63 KB'),
	// Owner ruling, 2026-10-30 (S-settings-reconcile): with Settings a production route, Rolldown
	// re-splits shared chunks (Toggle, format/bytes, Svelte's input bindings) these entries load;
	// the same modules cost more chunk overhead. Alerts 29 → 29.1 KB, Alert 45 → 45.8 KB, Detail
	// sections 33.9 → 34.5 KB.
	// Raised by the runner (§2.26): +69 B from the chunk re-split when /logs was added (S-logs-1).
	// X-alert-search-headroom: 29.2 → 26.3 KB. The New alert key loads after mount (−2.7 KB) and links
	// no longer load the nav table (−0.6 KB); measured 25.73 KB. Keep the rules by `alertOnDemand`.
	routeEntry('Alerts route (own JS + CSS)', alertsView, '19.04 KB'),
	// Alerts: first view 26.11 KB (limit = measured + 10%). Alert: 41.2 KB, so 45 KB (the §10.1 cap) holds:
	// the virtual list for long hit lists (VirtualList, its virtualiser, the hit row and composition bar).
	// Raised from 45.8 KB by the runner under owner-decisions §2.26 (docs/decisions/2026-10-31-owner-delegation.md).
	// Raised by the runner (§2.26): +86 B from the chunk re-split when /logs was added (S-logs-1).
	// X-alert-search-headroom: 45.40 KB (−0.57 KB, links no longer load the nav table); the limit is
	// kept so the cut is the headroom. Keep the rules by `alertOnDemand`.
	// X-web-followups-1124 (a raise for the runner's §2.26 call): 35.03 → 35.10 KB, measured 35,099 B (+69 B): VirtualList
	// keeps a focused row active through a new resetKey (the list's side of #1115's table fix).
	// X-import-verified-no (runner §2.26): 35.10 → 35.39 KB, measured 35,390 B (+290 B): the Imported badge and its help.
	// X-row-rail (runner §2.26, 2026-11-28): 35.39 KB → 35,584 B, measured 35,547 B (+0.16 kB: the row chunk), rounded up to 64 B.
	// X-crfix-web (runner §2.26, 2026-12-05): +116 B measured, the slow retry of a rejected /events stream (WEBCORE-03) in the shared events chunk.
	// X-alert-noun (runner grant, 2026-12-05): 35.75 KB → 35,844 B, measured 35,844 B (+94 B): DR-a-18's action row and the hidden notifications link.
	// X-dra-results-rows (runner §2.26, 2026-12-06): 35,844 → 35,912 B, measured 35,912 B (+68 B, after one trim round): the shared row's
	// narrow-tier actions rule (DR-a-10) and the seeders arrow before a never-scraped "—" (DR-a-11).
	// X-ctl-geometry (runner §2.26, 2026-12-11): 35,912 → 35,932 B, measured 35,932 B (+20 B, after one trim round): the shared
	// row's actions on the dense control token and 44 px tall under a coarse pointer (I23, P8).
	// X-notify-dispatch (runner §2.26, 2026-12-18): 35,932 → 36,050 B, measured 36,050 B (+118 B): the U20 notifications link,
	// shown now that alerts send.
	// X-va-results-list (runner grant, 2026-12-23): 36,416 → 37,444 B, measured 37,444 B (+1,028 B): the page scrolls the
	// list and keeps the reader's place when alerts arrive, and the shared row's fixes.
	// X-va-results-list-b (runner grant, 2026-12-23): 37,444 → 37,506 B, measured 37,506 B (+62 B): the shared row's
	// rule and hover tint, less type to find, which moved out of the list.
	// X-va-table-end (runner's under-100 B rule, 2026-12-24): 37,506 → 37,582 B, measured 37,582 B (+76 B): as Discover's.
	// X-va-page-frame-a (runner grant, 2026-12-25): 37,582 → 37,660 B, measured 37,653 B: an alert that's gone says so, and leads
	// back, even if its screen can't load.
	// X-va-small-marks (runner grant, 2026-12-25): 37,660 → 38,166 B, measured 38,154 B: the feed's whole address
	// with Copy.
	// X-va-page-frame (runner grant, 2026-12-25): 38,166 → 38,284 B, measured 38,272 B: the way back and the one state row.
	// X-va-large-text (2026-12-26): 38,284 → 38,308 B, measured 38,296 B: a list starts over once.
	// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 38,308 → 38,360 B, measured 38,348 B: the shared row's icon buttons and the room kept for them, and the cards.
	routeEntry('Alert route (own JS + CSS)', alertView, '38460 B'),
	routeEntry(
		'Settings overview (own JS + CSS)',
		own('/settings', { onDemand: [...settingsFirstView, ...settingsAbout] }),
		'31.8 KB'
	),
	// X-settings-trim: back at the §10.1 cap (44.95 kB measured) after the SRC-15a/LEGAL-1 raises.
	// CMP-9a: the Companions registry entry adds ≈ 80 B here, which the 20 B of headroom couldn't take.
	// OUT-2 (runner §2.26): back under the §10.1 cap (44.98 KB measured) after the registry's
	// default-only glob; it had been 45.1 KB at 45.06 KB measured.
	// X-session-draft-keep (runner §2.26): 45 → 45.5 KB, measured 45.45, for the same safety code.
	// UP-2 (runner §2.26): 32.44 → 32.55 KB, measured 32,542 B, for the Add torrent files registry
	// entry and the watch section's group heading.
	// X-vpn-bind-ui (runner §2.26): 32.55 → 33.14 KB, measured 33,132 B: the VPN interface field's
	// label, help, set note and keywords (en and zh) and the shared SettingField's set note.
	// X-vpn-companions part 2 (runner §2.26): 33.23 → 33.57 KB, measured 33.56 KB (+330 B): the VPN interface's
	// set note now says which companions follow it and states qBittorrent's limits (en and zh).
	// X-crfix-web (runner §2.26, 2026-12-05): +135 B measured, the slow retry of a rejected /events stream (WEBCORE-03) in the shared events chunk.
	// runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
	// 33.71 KB → 33,792 B, measured 33,722 B.
	// X-va-settings (runner §2.26, 2026-12-25), +~200 B: the scrolling list → 34,122 B, measured 34,110 B.
	// X-va-settings-b (runner §2.26, 2026-12-25): 34,122 → 34,154 B, measured 34,142 B.
	// X-dr-must-a (runner grant, 2026-12-26): 34,154 → 34,188 B, measured 34,176 B: true words in place of "yet".
	routeEntry('Settings section (own JS + CSS)', settingsSectionView, '34280 B'),
	// The engine's on-demand code on a Settings screen, still gated: 34.34 KB with S-settings-1's
	// screen (limit = measured + 10%). The production screen now uses it: missing chunks fail.
	entry('Settings controls (on demand)', settingsLazy, '38 KB'),
	entry('Settings edit chunk (on demand)', settingsEditLazy, '11380 B'),
	entry('Insights digest preview (on demand)', insightsDigestLazy, '1.9 KB'),
	entry('Insights print layout (on demand)', insightsPrintLazy, '1680 B'),
	// S-privacy-banner: measured + 10%.
	entry('Privacy banner (on demand)', privacyBannerLazy, '3.71 KB'),
	// runner §2.26, UP-1: measured 4220 B, the watch labels.
	// X-web-build-determinism (runner §2.26): 4,259 B on stable chunk names, 4,247 B with content
	// hashes; the names are measurement-only, their offset is −18 to +32 B.
	// UP-2 (runner §2.26): 4.26 → 4.8 KB, measured 4,798 B, for the watch section's labels and group
	// heading in en and zh.
	// X-vpn-bind-ui (runner §2.26): 4.8 → 5.3 KB, measured 5,299 B: the VPN interface field's strings.
	// X-vpn-companions part 2 (runner §2.26): 5.3 → 5.6 KB, measured 5.58 KB: the same set note.
	// X-trigram-switch (runner §2.26): 5.6 → 5.93 KB, measured 5,924 B: the Trigram index field's
	// label, help and keywords in en and zh.
	entry('Settings messages (on demand)', settingsMessagesLazy, '6020 B'),
	// X-crfix-integrations (runner grant, measured + ≤ 32 B): 4.3 → 4.51 KB, measured 4,480 B: the
	// "(not active yet)" labels and help on notification routing and the digest (en and zh).
	// X-notify-dispatch-b (runner §2.26, 2026-12-19): 4.51 KB → 4,583 B, measured 4,583 B (+73 B): the
	// webhook signing secret's label and help, and route help that says webhooks need one (en and zh).
	// X-windows-tz (runner §2.26, 2026-12-20): 4,583 → 4,672 B, measured 4,608 B + 64 B: the Digest
	// hour help says a container is UTC unless TZ is set, right on Windows too (en and zh).
	// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 4,672 → 4,757 B, measured 4,745 B: the email help's words.
	entry('Settings connection messages (on demand)', settingsConnectionMaps, '4860 B'),
	// + the listener steps beside the client and Torznab tests (X-sec-S6-18b, runner §2.26):
	// 14.2 → 16.23 KB, measured 15.98 kB.
	// X-notify-dispatch-b (runner §2.26, 2026-12-19): 16.23 KB → 18,438 B, measured 18,438 B (+2,208 B):
	// the webhook signing secret's widget (shown once, Copy, an inline confirm, the address warning,
	// waiting for a saved address).
	// X-secret-set-refresh (runner §2.26, 2026-12-20): 18,438 → 18,560 B, measured 18,453 B (+15 B):
	// the section re-read after Generate, so the routes see the secret as set at once.
	// The listener refusal says what to do beside a companion (X-sec-SD-14): 18,578 → 18,670 B,
	// measured 18,661 B.
	// X-va-dialogs (runner grant, 2026-12-24): 18,670 → 18,672 B, measured 18,672 B: the shared modal's changes.
	// + what to do when a mail test is refused, in both languages (X-sec-SD-26, runner grant,
	// 2026-12-24): 18,672 → 19,181 B, measured 19,181 B.
	// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 19,181 → 19,341 B, measured 19,329 B (+162 B): what to do when a part can't load.
	// X-source-says-listener: 19,341 → 17,490 B, measured 17.39 kB: the listener steps moved to a chunk shared with Sources, counted with the approval below.
	entry('Settings connection screens (on demand)', settingsConnectionsLazy, '17490 B'),
	// The listener approval step (X-sec-S6-18b), beyond a section's first view and the connection
	// screens' parts.
	entry(
		'Settings listener approval (on demand)',
		requireMeasuredJs(
			'Settings listener approval (on demand)',
			ownChunk(
				'src/lib/features/settings/screens2/ListenerApproval.svelte',
				[...settingsOnDemand, ...settingsEdit, ...settingsMessages],
				false,
				[...settingsSectionView, ...settingsConnectionsLazy]
			)
		),
		// X-source-says-listener (runner grant, 2026-12-27: measured + 100 B): 2.97 KB → 5,518 B, measured 5,418 B: with the listener steps' chunk, from the connection screens above.
		'5518 B'
	),
	// Security's password dialog, lock-out banner and navigation icon: measured + 10%.
	entry('Settings security parts (on demand)', settingsSecurityLazy, '26 KB'),
	// Security's key manager, proxy section and reveal dialog: measured + 10%.
	entry('Settings security keys and proxy (on demand)', settingsSecurityLaterLazy, '33.1 KB'),
	// About's diagnostics block and licence list (S-about): LIMIT_ABOUT_PARTS
	entry('Settings about parts (on demand)', settingsAboutPartsLazy, '3.44 KB'),
	// LEGAL-1: About → Legal, the notice's box, renderer and font wait. Measured 3.01 KB, limit =
	// measured + ~10%.
	entry('Settings about Legal Notice (on demand)', settingsAboutLegalLazy, '3390 B'),
	entry('Settings about icon and purpose (on demand)', settingsAboutModulesLazy, '450 B'),
	// Updates' release notes and history (S-updates): measured + 10%.
	entry('Settings updates parts (on demand)', settingsUpdatesPartsLazy, '3.2 KB'),
	entry('Settings updates advanced (on demand)', settingsUpdatesAdvancedLazy, '4.65 KB'),
	entry('Settings updates icon and purpose (on demand)', settingsUpdatesModulesLazy, '820 B'),
	// X-cmp-egress-ui (runner, §2.26): the parts 29 → 29.5 KB (InstallDialog's "where it runs" from
	// `runs`); the route editor on its own, measured 5.3 kB.
	// X-crfix-companions part 1 (runner §2.26, lazily loaded): the parts 29.5 → 29.75 KB, measured
	// 29.72 kB (+590 B): the template form's field for Lodestar's host data folder, its help and its
	// refusal in en and zh, which name Unraid's and Compose's places for it (CMP-03). The route editor measured 5.57 kB (+270 B: following the VPN
	// interface), inside its 6 KB.
	// X-crfix-companions part 2 (runner §2.26, lazily loaded): 29.75 → 31.75 KB, measured 31.49 kB
	// (+1.77 kB): the install dialog's downloads folder (CMP-02), with the field and input it now
	// imports, its help and seven refusal sentences in en and zh, and the remove dialog's kept folder.
	// + the install sandbox notice (X-sec-S6-16): 31.75 → 33.23 KB, measured 32.98 kB.
	// + the held-row panel (X-companion-sandbox-start): 33.23 → 35.16 KB, measured 34.91 kB.
	// + what a new web login password came to (X-sec-S6-05): 35.16 → 35.47 KB, measured 35.46 kB,
	// 0.13 of it a line that came to the templates meanwhile (X-sec-SD-09).
	// + what they share with the login setting (X-sec-S6-05-b): 35.47 → 35.5 KB, measured 35.47 kB;
	// the route editor 6 → 6.15 KB, measured 6.11 kB.
	// X-va-dialogs (runner grant, 2026-12-23): 35.5 KB → 35,732 B, measured 35,732 B: the shared modal's
	// backdrop, stacked footer, layers and keyboard scrolling.
	// X-cmp-add-watch (runner §2.26, 2026-12-25): 35,732 → 37,710 B, measured 37,698 B: the row of an app you
	// added: its address, what the checks see there and Remove address with its question, in en and zh.
	// X-cmp-first-start (runner §2.26, 2026-12-26): 37,710 → 37,958 B, measured 37,946 B: the install dialog
	// loads why a start failed.
	// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 37,958 → 37,985 B, measured 37,973 B (+38 B): what to do when a part can't load.
	// X-cmp-service-folder (runner grant, 2026-12-26): 37,985 → 38,139 B, measured 38,127 B: the service notice ahead of
	// the downloads folder, its line when it can't load, and a refusal's longer sentence.
	entry('Settings companions parts (on demand)', settingsCompanionsPartsLazy, '38230 B'),
	// X-prowlarr-login-always (2026-12-26): 6,240 → 5,700 B, measured 5,597 B.
	entry('Settings companions route editor (on demand)', settingsCompanionsRouteLazy, '5700 B'),
	// The row's web login and why a start failed (X-sec-S6-05): measured 3.19 kB,
	// 3.25 kB with what it says when it isn't asked for, and 3.37 kB with the reason for one that
	// couldn't be saved (X-sec-S6-05-b); 3.52 kB with one for settings that weren't confirmed and a
	// fuller warning (X-cmp-pins); 3,537 B with what to do about one that couldn't be saved (runner
	// grant, 2026-12-25). + the reason for a refused downloads folder (X-cmp-home-guard, runner
	// grant, 2026-12-25): 3,537 → 3,729 B, measured 3,729 B.
	// X-cmp-first-start (runner grant, 2026-12-25): 3,729 → 4,005 B, measured 3,993 B: the row loads it too.
	// X-cmp-temp-folder (runner §2.26: measured + 12 B): 4,005 → 4,026 B, measured 4,014 B: whom to sign in to
	// qBittorrent as.
	entry('Settings companions login and failure (on demand)', settingsCompanionsLoginLazy, '4120 B'),
	// Lodestar's own web login in place of yours (X-sec-S6-05-b): 7,860 → 2,200 B, measured 2,090 B, without the
	// choice of whom to ask (X-prowlarr-login-always, 2026-12-26).
	entry('Settings companions login setting (on demand)', settingsCompanionsAskLazy, '2200 B'),
	// How far a start got (X-cmp-first-start): the four sentences in en and zh,
	// measured 760 B. X-cmp-first-start-b (runner §2.26, 2026-12-26): 772 → 1,142 B, measured 1,130 B:
	// two more, for where programs can't run.
	entry('Companions start failure (on demand)', companionsStartLazy, '1230 B'),
	// What the Linux service can't do yet (X-cmp-service-folder), in en and zh, measured 517 B.
	// 529 → 569 B, measured 557 B (runner grant, 2026-12-26): it leaves room for a folder you opened.
	entry('Companions service notice (on demand)', companionsServiceLazy, '660 B'),
	entry('Settings companions icon and purpose (on demand)', settingsCompanionsModulesLazy, '1 KB'),
	// WK-16: Workers' icon and purpose line, measured 687 B; limit = measured + ~8%.
	entry('Settings workers icon and purpose (on demand)', settingsWorkersModulesLazy, '790 B'),
	// OUT-2: Outputs' 18+ dialog and Security's key flows measured 26.32 kB, limit 27 KB (~2.6%
	// headroom); its icon and purpose line 0.68 kB, limit 0.75 KB (measured + ~10%).
	entry('Settings outputs parts (on demand)', settingsOutputsPartsLazy, '27 KB'),
	entry('Settings outputs icon and purpose (on demand)', settingsOutputsModulesLazy, '800 B'),
	// Logging (S-logs-2): its server labels, and the event list, data kinds and privacy dialogs.
	// Measured 0.78 KB and 15.48 KB at first (limits = measured + 10%); 16.48 KB after the review
	// round (the unreadable-state banner, closing dialogs on leave).
	// S-logs-3: 0.95 KB for the console format's two option labels (runner decision, §2.26; the
	// brief allows up to 0.95 KB). Measured 0.89 KB.
	// runner §2.26, FX-4: B6 option labels for logging.console_level and logging.file_level (+~0.12 KB, on demand)
	entry('Settings logging messages (on demand)', settingsLoggingMap, '1130 B'),
	// The outputs' labels and help (S-logs-2b), split from Logging's map (runner, §2.26). Measured
	// 0.70 KB; limit = measured + 10%.
	entry('Settings logging output messages (on demand)', settingsLoggingOutputMap, '800 B'),
	// runner §2.26, 2026-11-01: CI measures +3 B over local (build variance); main red on 7ea22803 at 17,103 B
	// X-event-names-split: +0.31 KB for the loader map of the per-component name chunks, the lookups that skip inherited keys (runner
	// §2.26, 2026-11-11); measured 17.46 KB.
	entry('Settings logging parts (on demand)', settingsLoggingLazy, '17610 B'),
	// S-logs-3, X-event-names-split: every event's plain name and help, en and zh, one chunk per
	// component (was one 16.6 KB chunk). A new event grows one chunk; a new component needs a budget
	// here, or the build of this file fails. Limits = measured + max(10%, 300 B) (runner §2.26, 2026-11-11).
	...eventNamesComponents.map((c) => {
		const limit = eventNamesLimits[c];
		if (!limit) throw new Error(`size-limit: no budget for the ${c} event names; add it`);
		return entry(
			`Settings logging event names, ${c} (on demand)`,
			settingsLoggingNamesLazy[c],
			limit
		);
	}),
	// S-logs-2b: the outputs, the preview, the log files and the Danger zone, measured 9.81 KB.
	entry('Settings logging files and preview (on demand)', settingsLoggingFilesLazy, '10.8 KB'),
	// UP-2 (runner §2.26): Add torrent files' watch part (its form and the engine), loaded after the
	// upload part paints; measured 25,216 B, limit rounded up to the next 0.01 KB.
	// X-vpn-bind-ui (runner §2.26): 25.22 → 25.33 KB, measured 25,327 B: the shared SettingField's
	// set note (a field's `set_note` message while it holds a value).
	// X-crfix-web (runner §2.26, 2026-12-05): +86 B measured, the slow retry of a rejected /events stream (WEBCORE-03) in the shared events chunk.
	entry('Settings upload watch part (on demand)', settingsUploadWatchLazy, '25440 B'),
	// Each hand-built screen's first view (the route without the form, plus its body), against the
	// 45 KB route cap (§10.1).
	// A new registry entry adds ≈ 65–85 B to every one of these and to "Settings section" (its
	// title ≈ 25 B, the entry with its icon and body loaders ≈ 40–60 B; the note at the top of
	// shell/screens.ts). Before X-settings-registry-slim each also carried its purpose and an eager
	// icon; those now load after the first view, so every view has ≥ 1.3 KB headroom.
	// runner §2.26, S-filters-2c: Filters & Safety keeps its −2.43 KB (the change flow loads on the
	// first change, through the flows' door): measured 30.54 KB, limit = measured + ~10% of the cut.
	// SRC-15a (runner §2.26): FiltersScreen and NotificationsScreen +64 B each for the Sources registry
	// entry in the shared chunk (measured residue 56 and 59 B, rounded up to 64 B).
	// LEGAL-1 (runner §2.26): FiltersScreen +64 B again, for the Legal Notice gate in the shared API
	// and events clients (measured 31.08 KB). X-settings-trim brought NotificationsScreen (44.99 KB
	// measured) back under the §10.1 45 KB route cap, so it has the default limit again.
	// X-web-hygiene-1107 (runner §2.26): NotificationsScreen 45 → 45.1 KB (+100 B), measured 45.01 KB, for the
	// field menu's keyboard-open flag in the shared SettingField. No other budget moves.
	// X-auth-early-401 (runner §2.26): Notifications 45.5 → 45.51 KB, measured 45,502 B, for the
	// early-401 replay in the shared API client (rounded up to the next 0.01 KB).
	// X-session-draft-keep (runner §2.26): Notifications 45.2 → 45.5 KB (measured 45.49), Insights
	// 45 → 45.3 (45.28), Language 45 → 45.1 (45.08): the engine's safety code in the first view (the
	// secret flag for list fields, in-flight save tracking, the draft block after Sign out). The 401
	// path is on demand. X-settings-leave-guard-split is the planned give-back.
	// X-filter17-fix (runner grant, 2026-12-27: measured + 100 B): FiltersScreen 33,030 → 33,328 B: the
	// torrents you marked as abuse.
	// X-safety-toggles (runner §2.26): FiltersScreen 31.14 → 31.42 KB, measured 31,414 B, for the
	// rules' names: the holder that loads them on demand, RuleLabel and the core rows' danger style.
	// SRC-15a: the Sources screen's first view measured 29.24 KB, limit = measured + ~2.6%.
	// SRC-15b: the Sources first view measured 30.54 KB (was 29.97 KB: the dialogs' loader, their state
	// and the purge button), limit = measured + ~1.2%; the dialogs load on demand, 36.2 KB, limit 37 KB.
	// SRC-16: the Jobs screen's first view measured 27.59 KB, limit = measured + ~3.3%.
	// X-sources-restructure: the Sources first view measured 33.59 KB (was ~30.7 KB): the filter box,
	// collapsible groups with their summary, rows that expand (~2 KB) and the consent legend, whose
	// text is in en and zh (~0.9 KB). Limit = measured + ~1.2%.
	// X-page-frame (runner §2.26): Settings Section 45.5 → 45.58, Filters 31.42 → 31.53, Sources 34 →
	// 34.04, Notifications 45.51 → 45.66, Insights 45.3 → 45.45, Language 45.1 → 45.24 KB (+30 to
	// +150 B each): the one h1 class string (28 px display, focus ring, wrap-anywhere) where it was
	// `text-title font-semibold`.
	// X-settings-find (runner §2.26): field search's first-view wiring (the lazy import, the `/` key,
	// the lazy nav icons) and the two I18 fixes cost 88 to 117 B on each of these, measured on main
	// at 45.55 (Section), 31.51 (Filters), 34.04 (Sources), 45.63 (Notifications), 45.41 (Insights)
	// and 45.24 KB (Language, 45.2 before). Limits = measured, rounded up to 0.01 KB.
	// UP-2 (runner §2.26): the Add torrent files registry entry and the watch section's labels (its
	// group heading) in every first view, measured and rounded up to the next 0.01 KB: Filters 31.64
	// → 31.72 (31,712 B), Sources 34.15 → 34.23 (34,223 B), Notifications 45.78 → 45.87 (45,870 B),
	// Insights 45.56 → 45.67 (45,663 B), Language 45.33 → 45.43 (45,430 B), Logging 45 → 45.06
	// (45,059 B), Integrations 45 → 45.04 (45,038 B). Add torrent files' own first view: 27.42 KB
	// (27,415 B), its watch part on demand (below). Also Settings section 32.44 → 32.55, Settings
	// messages 4.26 → 4.8 and Settings find 5.87 → 6 KB (the `import` navigation icon). After
	// main came in (runner, 2026-11-27): Companions 33 → 33.08 (33,074 B).
	// UP-2 (runner §2.26): 27.42 → 27.68 KB, measured 27,679 B (+259 B): the two final states
	// (proxy_too_large, turned_away), their messages and the Retry hold.
	// X-vpn-bind-ui (runner §2.26): the shared SettingField's set note, +106 to +112 B each, measured
	// and rounded up to the next 0.01 KB: Notifications 45.87 → 45.99 (45,982 B), Insights 45.67 →
	// 45.78 (45,775 B), Language 45.43 → 45.54 (45,539 B), Logging 45.06 → 45.17 (45,169 B),
	// Integrations 45.04 → 45.15 (45,150 B).
	// WK-16 (runner §2.26, ≤ 85 B approved): the Workers registry entry (its title in en and zh, the
	// entry and its three lazy chunks in the preload list) is +82 to +85 B on every Settings first
	// view, measured and rounded up to the next 0.01 KB: Filters 31.79 → 31.87 (31,870 B), Companions
	// 33.16 → 33.24 (33,233 B), Sources 34.3 → 34.39 (34,383 B), Notifications 46.03 → 46.11
	// (46,106 B), Insights 45.82 → 45.9 (45,897 B), Language 45.58 → 45.67 (45,661 B), Logging
	// 45.21 → 45.29 (45,290 B), Integrations 45.19 → 45.28 (45,272 B), Upload 27.76 → 27.84
	// (27,838 B). Also Settings section 33.19 → 33.23 (33,229 B, +73 B). Workers' own first view:
	// 32,366 B, under the 45 KB default.
	// X-vpn-companions part 2 (runner §2.26): Companions 33.24 → 33.5 KB, measured 33.47 KB (+230 B): each
	// row's line on whether it follows the VPN interface (three sentences, en and zh).
	// X-crfix-companions part 3 (runner §2.26, call 3): Companions 33.5 → 33.6 KB, measured 33.59 KB
	// (+90 B): the row's sentence for `managed_source_in_use`, which says to keep using your own
	// Prowlarr (en and zh), rather than the general one, and `sink_refused` naming Sources too.
	// X-crfix-web (runner §2.26, 2026-12-05): the slow retry of a rejected /events stream
	// (WEBCORE-03) in the shared events chunk, measured: Notifications +122 B, Insights +123 B,
	// Language +117 B, Logging +126 B, Integrations +118 B.
	// X-crfix-integrations (runner grant, measured + ≤ 32 B): the "(not active yet)" labels and help
	// on notification routing, the digest and the search log (en and zh), trimmed to one help
	// sentence per group first: Notifications 46.24 → 46.51 KB (46,487 B), Insights 46.03 → 46.24 KB
	// (46,217 B).
	...settingsHandBuilt.map(({ name, files }) =>
		entry(
			`Settings ${name} (first view)`,
			files,
			// X-va-page-frame-a (runner §2.26, 2026-12-25), about +65 B on each of the 12 below, limits measured + 12 B: the
			// route's `error` helper, for an unknown screen. One shared part counted twelve times: a reader loads it once.
			// X-va-page-frame (2026-12-25): about 243 B smaller each, so the 12 limits are measured + 12 B again.
			// X-va-large-text (runner grant, 2026-12-26): +159 to 176 B each, limits measured + 12 B: long labels wrap, a locked field
			// looks locked, and the menu's group headings hide no item by half.
			name === 'FiltersScreen'
				? // X-sec-cr-filter-ui (runner §2.26): 31.87 → 32.0 KB, measured 31.98 kB, for the pack
					// conditions notice's on-demand load at the top of the screen, where a user lands.
					// runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B: 32.0 KB → 32,192 B,
					// measured 32,080 B.
					// X-filter16-fix (runner §2.26): 32,192 → 32,330 B, measured 32,298 B (main 32,116 B), for
					// loading the notice about exceptions that don't apply; its text is on demand.
					// X-va-settings (runner §2.26, 2026-12-25), +~232 B: the scrolling list → 32,707 B, measured 32,695 B.
					// X-va-settings-b (runner §2.26, 2026-12-25): 32,707 → 32,750 B, measured 32,738 B.
					// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 32,761 → 32,926 B, measured 32,914 B (+162 B): what to do when a part can't load.
					// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 32,926 → 32,941 B, measured 32,929 B: why a tier of Block this isn’t offered.
					'33328 B'
				: name === 'JobsScreen'
					? // X-va-settings (runner §2.26, 2026-12-25), +~232 B: the Settings list scrolls by itself, at the current screen:
						// 28,608 → 28,789 B, measured 28,777 B.
						// X-va-settings-b (runner §2.26, 2026-12-25): 28,789 → 28,826 B, measured 28,814 B.
						// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 28,808 → 28,823 B, measured 28,811 B (+15 B): what to do when a part can't load.
						'28920 B'
					: name === 'BlocklistsScreen'
						? // X-va-settings (runner §2.26, 2026-12-25), +~232 B: the Settings list scrolls by itself, at the current screen:
							// 30,720 → 30,864 B, measured 30,852 B.
							// X-va-settings-b (runner §2.26, 2026-12-25): 30,864 → 30,903 B, measured 30,891 B.
							// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 30,878 → 30,893 B, measured 30,881 B (+15 B): what to do when a part can't load.
							'30990 B'
						: name === 'CompanionsScreen'
							? // + the install sandbox notice (X-sec-S6-16): 33.6 → 34.22 KB, measured 33.97 kB.
								// + the held row (X-companion-sandbox-start): 34.22 → 34.46 KB, measured 34.27 kB.
								// + loading the web login's part (X-sec-S6-05): 34.46 → 34.6 KB, measured 34.47 kB.
								// + the page's own value in the API client (X-sec-SD-01): 34,848 B, measured 34,807 B.
								// + the login setting's button and panel (X-sec-S6-05-b): 35,040 B, measured 34,996 B.
								// X-va-settings (runner §2.26, 2026-12-25), +~232 B: the Settings list scrolls by itself, at the current screen:
								// 35,040 → 35,180 B, measured 35,159 B.
								// X-va-settings-b (runner §2.26, 2026-12-25): 35,180 → 35,217 B, measured 35,205 B.
								// X-cmp-add-watch (runner §2.26, 2026-12-25): 35,041 → 35,118 B, measured 35,106 B: loading an added app's part.
								// X-cmp-first-start (runner §2.26, 2026-12-26): 35,118 → 35,364 B, measured 35,352 B: Logs and
								// the reason for an install that was undone.
								// X-va-large-text (runner §2.26, 2026-12-26): 35,364 → 35,511 B, measured 35,499 B on the merged tree.
								// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 35,511 → 35,755 B, measured 35,743 B (+244 B): what to do when a part can't load.
								// X-dr-must-a (runner grant, 2026-12-26): 35,755 → 35,791 B, measured 35,779 B: true words in place of "yet".
								// X-cmp-temp-folder (runner §2.26: measured + 12 B): 35,791 → 35,804 B, measured 35,792 B: the same.
								'35900 B'
							: name === 'SourcesScreen'
								? // X-crfix-sources-b (runner §2.26): 34.39 → 35.9 KB, measured 35.55 kB: SRC-06's pacing and failure wording and WEBFEAT-03's intro, en and zh.
									// X-va-settings (runner §2.26, 2026-12-25), +~232 B: the scrolling list → 36,280 B, measured 36,268 B.
									// X-va-settings-b (runner §2.26, 2026-12-25): 36,280 → 36,334 B, measured 36,322 B.
									// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 36,317 → 36,332 B, measured 36,320 B (+15 B): what to do when a part can't load.
									// X-source-says-listener (runner grant, 2026-12-27: measured + 100 B): 36,430 → 36,647 B, measured 36,547 B: loading who listens where a source is refused.
									'36647 B'
								: name === 'NotificationsScreen'
									? // X-notify-dispatch-b (runner §2.26, 2026-12-19): 46.51 KB → 46,548 B, measured
										// 46,548 B (+38 B): the form engine's own control for a server-made secret.
										// runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
										// 46,548 → 46,720 B, measured 46,643 B.
										// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 47,018 → 47,043 B, measured 47,031 B (+25 B): what to do when a part can't load.
										// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 47,043 → 47,076 B, measured 47,064 B (+33 B): what to do when a part can't load.
										// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 47,076 → 47,162 B, measured 47,150 B: the email help's words.
										'47250 B'
									: name === 'InsightsScreen'
										? // X-notify-dispatch-b (runner §2.26, 2026-12-19): 46.24 KB → 46,252 B, measured
											// 46,252 B (+12 B), the same.
											// runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
											// 46,252 → 46,464 B, measured 46,346 B.
											// X-va-settings-b (runner §2.26, 2026-12-25): 46,784 → 46,802 B, measured 46,790 B.
											// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 46,774 → 46,789 B, measured 46,777 B (+15 B): what to do when a part can't load.
											// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 46,789 → 46,976 B, measured 46,964 B (+187 B): what to do when a part can't load.
											'47070 B'
										: name === 'LanguageScreen'
											? // runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
												// 45.79 KB → 45,952 B, measured 45,856 B.
												// X-va-settings-b (runner §2.26, 2026-12-25): 46,272 → 46,289 B, measured 46,277 B.
												// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 46,277 → 46,303 B, measured 46,291 B (+26 B): what to do when a part can't load.
												'46400 B'
											: name === 'LoggingScreen'
												? // runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
													// 45.42 KB → 45,568 B, measured 45,480 B.
													// X-va-settings-b (runner §2.26, 2026-12-25): 45,888 → 45,928 B, measured 45,916 B.
													// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 45,913 → 46,091 B, measured 46,079 B (+178 B): what to do when a part can't load.
													'46180 B'
												: name === 'IntegrationsScreen'
													? // X-notify-dispatch-b (runner §2.26, 2026-12-19): 45.4 KB → 45,449 B,
														// measured 45,449 B (+49 B), the same.
														// runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
														// 45,449 → 45,632 B, measured 45,539 B.
														// X-va-settings-b (runner §2.26, 2026-12-25): 45,952 → 45,973 B, measured 45,961 B.
														// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 45,945 → 45,971 B, measured 45,959 B (+26 B): what to do when a part can't load.
														// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 45,971 → 46,004 B, measured 45,992 B (+33 B): what to do when a part can't load.
														'46100 B'
													: name === 'UploadScreen'
														? // runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
															// 27.84 KB → 28,032 B, measured 27,906 B.
															// X-va-settings (runner §2.26, 2026-12-25), +~232 B: the Settings list scrolls by itself, at the current screen:
															// 28,288 → 28,447 B, measured 28,435 B.
															// X-va-settings-b (runner §2.26, 2026-12-25): 28,447 → 28,484 B, measured 28,472 B.
															// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 28,456 → 28,471 B, measured 28,459 B (+15 B): what to do when a part can't load.
															'28560 B'
														: name === 'UpdatesScreen'
															? // Room for X-sec-SD-06 beside X-sec-SD-01-b and X-sec-SD-23 (runner §2.26, 2026-12-23):
																// 45 KB → 45,248 B, measured 45,176 B with all three.
																// X-va-settings-b (runner §2.26, 2026-12-25): 45,248 → 45,283 B, measured 45,271 B.
																// X-update-failure-words (runner §2.26, 2026-12-26): 45,105 → 45,582 B, measured 45,570 B (main 45,082 B): why a
																// rollback didn't happen, in words (en, zh).
																// X-va-large-text (runner §2.26, 2026-12-26): 45,582 → 45,741 B, measured 45,729 B on the merged tree.
																// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 45,741 → 45,966 B, measured 45,954 B (+225 B): what to do when a part can't load.
																// X-cmp-first-start-b (runner §2.26, 2026-12-26): 45,966 → 46,035 B, measured 46,023 B: the reason for
																// programs that can't run names the Linux service file (en, zh).
																// X-update-outcomes (runner §2.26, 2026-12-26): 46,035 → 46,400 B, measured 46,388 B on the merged tree: what waits for a restart of
																// Windows has a notice, a rollback that stopped has words, and the newer of two answers wins.
																// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 46,400 → 46,437 B, measured 46,425 B: which update waits for Windows.
																// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 46,437 → 46,500 B, measured 46,488 B: what to do when an install can’t update itself.
																// X-sec-SD-15 (runner grant, 2026-12-26: measured + 100 B): 46,590 → 46,895 B, measured 46,873 B: the Roll back dialog says what stays and what goes back.
																'46895 B'
															: '45 KB'
		)
	),
	// Appearance's theme picker and custom theme editor, each beyond the screen's first view.
	entry('Appearance theme picker (on demand)', settingsPickerLazy, '5.5 KB'),
	entry('Appearance 18+ dialog (on demand)', settingsAdultLazy, '20.6 KB'),
	entry('Appearance theme editor (on demand)', settingsEditorLazy, '13 KB'),
	// Filters & Safety: its change dialogs and its review queue, beyond the screen's first view.
	// runner §2.26, S-filters-2c: the change flow moved here from the Filters first view (−2.43 KB
	// there); Block dialog +1.4 KB. Was 34.4 KB.
	// X-safety-undo-danger (runner §2.26): +133 B for Undo's loosening derivation and its Apply
	// label (measured 36,031 B); the pack panels' +1 B is chunk-hash and gzip drift (7,912 B).
	// X-va-dialogs (runner grant, 2026-12-23): 36.04 KB → 36,272 B, measured 36,272 B: the same modal
	// changes as Settings companions parts.
	// X-filter17-fix (runner grant, 2026-12-27: measured + 100 B): 36,272 → 36,914 B: what confirming also refuses.
	// X-claim-origin-shown (runner §2.26): 36,914 → 37,052 B: Reveal name says when a name is a listing's.
	entry('Filters dialogs (on demand)', filtersDialogsLazy, '37052 B'),
	// X-claim-origin-shown (runner §2.26): 3.1 KB → 3,575 B: what was judged on a source's listing.
	entry('Filters review queue (on demand)', filtersQueueLazy, '3575 B'),
	// X-safety-toggles (runner §2.26): the rules' and packs' names, measured 4,013 B; it replaces
	// "Filters pack descriptions" (1.6 KB). The packs list (1,557 B) and the pack panels (7,907 B)
	// lost their pack ids and descriptions to it, so their limits fall to the measured sizes.
	entry('Filters rule names (on demand)', filtersRuleTextLazy, '4120 B'),
	// X-sec-cr-filter-ui (runner §2.26): the packs list 1.56 → 1.92 KB (measured 1.91 kB) for the
	// per-pack condition mark; the pack panels 7.92 → 8.27 KB (measured 8.26 kB) count the same,
	// since they import the packs list's chunk.
	// X-va-page-frame (runner grant, 2026-12-25): 1,920 → 1,936 B, measured 1,930 B: the relative time without a space before a full stop.
	// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 1,936 → 1,955 B, measured 1,943 B (+13 B): what to do when a part can't load.
	entry('Filters packs list (on demand)', filtersPacksLazy, '2050 B'),
	entry('Filters pack panels (on demand)', filtersPackPanelsLazy, '8360 B'),
	entry('Filters pack impact (on demand)', filtersPackImpactLazy, '2.4 KB'),
	// X-claim-origin-shown (runner grant, 2026-12-27: measured + 100 B): the core's drops that were judged on a source's listing.
	entry('Filters drops on a listing (on demand)', filtersListedLazy, '2346 B'),
	// X-filter17-fix (runner grant, 2026-12-27: measured + 100 B): the torrents you marked as abuse, and what marking one also refuses.
	entry('Filters marked torrents (on demand)', filtersMarkedLazy, '4623 B'),
	// X-sources-restructure: 41.3 KB; this walk includes the screen's own chunk, so it grows with the
	// first view above (the dialogs are unchanged). Limit = measured + ~1.2%.
	// X-crfix-sources-b (runner §2.26): 41.8 → 43.18 KB, measured 42.75 kB: the same messages, in the shared chunk.
	// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 43,180 → 43,229 B, measured 43,217 B: as Sources config dialog.
	// X-consent-gate-lift-account (runner grant, 2026-12-27: measured + 100 B): 43,320 → 43,726 B, measured 43,626 B: the way from the Account dialog to a missing address, and refusals that don't say nothing was changed after a save.
	// X-source-says-listener (runner grant, 2026-12-27: measured + 100 B): 43,726 → 43,958 B, measured 43,858 B: the screen's own chunk, as in its first view.
	entry('Sources dialogs (on demand)', sourcesDialogsLazy, '43958 B'),
	// X-sec-SD-12 (runner §2.26): 6 → 6.2 KB, measured 6.17 kB: what a changed address does to the
	// saved credentials and the source, before and after the save.
	// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 6,200 → 6,573 B, measured 6,561 B: 38 texts that were in English on the Chinese page.
	entry('Sources config dialog (on demand)', sourcesConfigLazy, '6670 B'),
	// WK-16: a worker's drawer with its budget form, and the add, release, revoke and purge dialogs,
	// measured 45,010 B; limit = measured + ~1%.
	// X-va-dialogs (runner grant, 2026-12-23): 45.46 KB → 45,712 B, measured 45,712 B: the same modal
	// changes as Settings companions parts.
	// X-workers-say-so (runner §2.26, 2026-12-25): 45,712 → 45,898 B, measured 45,878 B: what the CPU and
	// memory limits do, and longer texts for a drained and an offline worker, in en and zh.
	// X-va-large-text (runner grant, 2026-12-26): 45,898 → 45,915 B, measured 45,903 B (+14 B): the segmented control's options wrap.
	entry('Workers drawer and dialogs (on demand)', workersLaterLazy, '45980 B'),
	// X-cmp-egress-ui (runner, §2.26): 27 → 27.5 KB for the install dialog's "where it runs".
	// X-crfix-companions part 2 (runner §2.26): 27.5 → 29.25 KB, measured 29.06 kB (+1.65 kB): the
	// same install dialog's downloads folder (CMP-02).
	// + the install sandbox notice (X-sec-S6-16): 29.25 → 31.18 KB, measured 30.93 kB.
	// + the restart's sandbox acceptance (X-companion-sandbox-start): 31.18 → 31.48 KB, measured 31.23 kB.
	// X-va-dialogs (runner grant, 2026-12-23): 31.48 KB → 31,543 B, measured 31,543 B: the same modal
	// changes as Settings companions parts.
	// X-cmp-first-start (runner grant, 2026-12-25): 31,543 → 31,972 B, measured 31,960 B: the same dialog, and
	// why a start failed once it's closed.
	// X-cmp-service-folder (runner grant, 2026-12-25): 31,972 → 32,083 B, measured 32,071 B: the same dialog.
	// 32,083 → 32,265 B, measured 32,253 B: its line when it can't load.
	// X-source-says-listener: limit = measured 19,801 B + 100 B. It counts the screen's own chunk.
	entry('Sources listener and approval (on demand)', sourcesListenerLazy, '19901 B'),
	entry('Sources companion chip and setup (on demand)', sourcesCompanionLazy, '32265 B'),
	// S-filters-2c: the flows' one door, `flows-door.ts`: the root's preload list (~0.5 KB), fetched
	// before the flows on the first change from Filters, a result's menu, the drawer or /t, as Save
	// search's loader is. Measured 0.53 KB; limit = measured + 10%.
	entry('Filters flows door (on demand)', filtersDoorLazy, '660 B'),
	// "Send to client" (S-send): the module the drawer, /t, the row menu and `s` load after mount
	// or on a press, with the settings read, the POST and the toasts.
	entry(
		'Send to client (on demand)',
		requireMeasuredJs(
			'Send to client (on demand)',
			ownChunk('src/lib/features/detail/send.ts', [], false, engagedSearch)
		),
		'5 KB' // measured 4.6 KB (settings read, POST, toasts, the key), over the first views' budgets
	),
	// General's export panel beyond the section's first view, and what a hand-built body loads on an
	// interaction (Keyboard's shortcut sheet and toggle): limit = measured + 10%.
	entry('Settings screen extras (on demand)', settingsExtrasLazy, '25 KB'),
	// The registry's purpose lines and notices, and the generated screens' navigation icons
	// (X-settings-registry-slim): measured 0.87 KB and 1.5 KB, limits = measured + 10%.
	entry('Settings screen purposes (on demand)', settingsAboutLazy, '1040 B'),
	// The restart banner (X-restart-banner): loaded by the chrome's watch once a change waits for a
	// restart (or a new address waits to be kept) and mounted on the body as a floating tray, never
	// part of a first view. Measured beyond a Settings section's first view, where it mostly shows;
	// behind its buttons, the dialog, Review (it reads the form engine), the Restarting page and the
	// address prompt are separate on-demand chunks.
	entry(
		'Restart banner (on demand)',
		requireMeasuredJs(
			'Restart banner (on demand)',
			ownChunk(RESTART_BANNER, restartParts, false, settingsSectionView)
		),
		// X-setup-vpn-first (runner grant, 2026-12-27: measured + 100 B): 5,380 → 5,559 B, measured 5,459 B: chunks moved, the banner is unchanged.
		'5559 B'
	),
	entry(
		'Restart flow (on demand)',
		requireMeasuredJs(
			'Restart flow (on demand)',
			ownChunk(RESTART_BANNER, restartParts, true, settingsSectionView)
		),
		'29.4 KB'
	),
	entry('Settings screen icons (on demand)', settingsIconsLazy, '1.66 KB'),
	// runner §2.26, X-dra-companions-nav: the Settings shell hides screens that can't act (DR-a-22), +~100 B:
	// 6 KB → 6,400 B, measured 6,292 B (with the command palette's own `/system` check).
	// X-va-settings (runner §2.26, 2026-12-25): 6,400 → 9,931 B, measured 9,919 B (main 6,241 B): the hand-built
	// screens' 39 parts, each with its label and search words (en, zh), and the scroll and focus on arrival.
	// X-va-settings-b (runner §2.26, 2026-12-25): 9,931 → 9,984 B, measured 9,972 B: a scroll in the
	// frame in which something loads is the person's too; one that a shorter page makes isn't.
	// X-about-support (runner §2.26, 2026-12-25): 9,984 → 10,227 B, measured 10,224 B: About's Version, Support this project and
	// Build details, with more search words for its other parts (en, zh).
	// X-va-large-text (runner grant, 2026-12-26): 10,227 → 10,510 B, measured 10,498 B (+285 B): the menu's group headings hide no item by half.
	// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 10,510 → 10,534 B, measured 10,522 B: "adult" finds Outputs.
	entry('Settings find (on demand)', settingsFindLazy, '10630 B'),
	// X-va-page-frame-a: with the full-page state screen it shows.
	entry('Alert that is gone (on demand)', onDemandOf('/alerts/[id]', alertMissing), '3466 B'),
	// The dialogs' on-demand code (Bits UI overlays, Dialog, both dialogs), still gated.
	entry(
		'Alert dialogs (on demand)',
		[
			...new Set([
				...onDemandOf('/alerts', alertDialogs),
				...onDemandOf('/alerts/[id]', alertDialogs)
			])
		],
		'22 KB' // measured 19.98 KB + 10% (X-alert-noun: Create alert's dialog now loads from Search, see below)
	),
	// The Alerts pages' key commands with the key registry, and Save search's one-hop loader
	// (X-alert-search-headroom): loaded after mount or on the first press.
	entry(
		'Alerts key commands (on demand)',
		requireMeasuredJs(
			'Alerts key commands (on demand)',
			ownChunk('src/lib/features/alerts/commands.ts', [], false, [...alertsView, ...alertView])
		),
		'3.5 KB' // measured 3.17 KB + 10%
	),
	entry(
		'Save search loader (on demand)',
		requireMeasuredJs(
			'Save search loader (on demand)',
			ownChunk(
				'src/lib/features/search/toolbar/save-dialog.ts',
				[/features\/alerts\/SaveSearchDialog\.svelte$/],
				false,
				[...engagedSearch, ...resultsLoaded, ...toolbarLazy]
			)
		),
		'590 B' // measured 0.49 KB + 10%
	),
	// X-alert-noun: the Create alert bar, its loader and the dialog behind it, which load only with
	// `create-alert` in the URL; beyond what the results panel has loaded.
	entry(
		'Create alert from Search (on demand)',
		requireMeasuredJs(
			'Create alert from Search (on demand)',
			ownChunk('src/lib/features/alerts/AlertFromSearchBar.svelte', [], false, [
				...engagedSearch,
				...resultsLoaded,
				...toolbarLazy
			])
		),
		'30.1 KB' // measured 27.38 KB + 10%: the bar, the loader, the dialog and Bits UI's overlay code
	),
	// Limits are measured + 10%. Over the 15 KB target (§10.1) because the first view carries the
	// Drawer primitive, ~40 messages, the Svelte runtime and key registry only this view uses so far, and
	// the format and API helpers; the tree and virtual list are in the on-demand entry.
	// Detail (S-detail): the first view is the header and the summary. Contents (composition and the
	// file tree with its virtual list), Parsed and the error state are separate chunks that load as
	// their section scrolls near or an error shows, each gated by the on-demand entry.
	// Beyond Live's mount set (runner, 2026-10-24: 41.5 KB, under the 45 KB per-view cap). VirtualList
	// and its virtualiser are 12 KB of it, the panel 5.2 KB, the row 3.9 KB, the row actions 1.9 KB;
	// the rest is what the shell's Chrome would bring too (the key registry, the event client).
	// runner, 2026-10-31, S-search-5: +1.5 KB for the view switch, selection store, `x` key and announce;
	// still under the 45 KB per-view cap (§10.1).
	// Raised by the runner (§2.26): +92 B from the chunk re-split when /logs was added (S-logs-1).
	// X-alert-search-headroom: 42.73 KB (−0.54 KB, links no longer load the nav table); the limit is
	// kept so the cut is the headroom. Build links with `$lib/shell/density`.
	// Search results: don't import `$lib/keys` (the registry), `$lib/shell/nav`, settings code or
	// detail/ code into it. Load them after mount (ResultsPanel's onMount) or through a door; the
	// keys are gated by "Search results key commands (on demand)".
	// X-results-drawer-adaptive (runner §2.26): +7 B for the row's 720 and 600 px container tiers
	// (40,617 B), rounded up to 0.1 kB.
	// X-ui-guards (runner §2.26): 40,600 B on main → 40,753 B with Bold icons, rounded up at 0.01 kB. A reshuffle:
	// the shared search glyphs moved here from the cards and the live banner, whose limits fall with it.
	// X-labels (runner §2.26): 40,755 → 40,821 B, the composition text in lower case ("82% video").
	// X-page-frame (runner §2.26, §2.18 port): 40.83 → 40.84 KB. `main` measures 40,832 B in CI's build and
	// #1028 adds 0 B to this chunk; the old limit left `main` 2 B inside its edge.
	// X-pseudo-text-gaps (runner §2.26): 40.84 → 40.85 KB. 40,822 → 40,841 B: RelativeTime passes the
	// catalogue's `common_just_now`, about 19 B in each chunk that uses it.
	// +0.01 kB: hashed chunk-name compression noise (X-hit-resolution: a renamed table chunk costs Results 3 B; no code moved). Runner, r14.
	// GS-5 (runner §2.26): 40,832 B on main → 43.5 KB. Grouped results paint with "+N other versions"
	// (Others and its styles), the account's Group versions choice the first request needs (grouping,
	// the groups count and their messages), the tree grid's attributes and the live banner's match of
	// a grouped answer; opening a group is its own on-demand entry below. Rounded up to 0.01 KB.
	// X-gs-followups (runner §2.26): 43.51 → 43.70 KB, measured 43,696 B (+200 B): the active row
	// carried across a view switch by hash and the clear-then-set re-announce of a group's load.
	// X-web-followups-1124 (a raise for the runner's §2.26 call): 43.70 → 43.78 KB, measured 43,777 B (+77 B): VirtualList
	// keeps a focused row active through a new resetKey, so j/k carry on from it after a re-sort.
	// X-gs-followups-2 (runner §2.26): 43.78 → 43.76 KB, measured 43,752 B (−25 B): the Table keeps
	// the row carried into it (no re-set on mount), less the reset to row 1 for a new query's rows.
	// X-import-verified-no (runner §2.26): 43.76 → 44.09 KB, measured 44,089 B (+329 B): the Imported badge and its help.
	// UX-start (runner §2.26): 44.09 -> 44.224 KB, measured 44,195 B (one trim round, compacting pillState's branches, saved nothing): shell/status.ts, which this chunk carries, gained the "warming up" branch and the found/stored fields.
	// X-zero-rescue (runner §2.26): 44,224 → 44,416 B, measured 44,377 B (+153 B), rounded up to 64 B: the panel's lazy mount of the rescue chunk and the hint it hides. The rescue itself is its own entry below.
	// X-row-rail (runner §2.26, 2026-11-28): 44,416 → 44,672 B, measured 44,634 B (+0.22 kB, ceiling 45.0 kB): the row's badges.ts, +N chip, badge buttons and seeders words.
	// X-vpn-bind-ui: pillState's vpn_down branch in shell/status.ts (+14 B) fits under it: 44,648 B measured with X-row-rail merged.
	// X-index-ready-partial (runner §2.26, 2026-11-30): 44,672 → 44,736 B, measured 44,707 B (+59 B, after one trim
	// round that moved the crawler follow into the banners chunk): the "still loading" message and the panel's loading branch.
	// X-crfix-search-api-r2 (runner §2.26, 2026-12-05): 44,736 → 44,836 B, measured 44,810 B (+86 B): the
	// localised "This search took too long" message (en, zh), so zh users don't get the server's English.
	// X-crfix-web (runner §2.26, 2026-12-05): +105 B measured, the slow retry of a rejected /events stream (WEBCORE-03) in the shared events chunk.
	// RX-2 (runner §2.26): 44,941 → 44,990 B measured (+49 B, after a trim round that keeps the
	// banners chunk mounted once loaded, as it shows only what applies): the results' `stopped` and its
	// seconds, and the banners chunk loading with a query that holds a `/`. Limit at the 45.0 kB ceiling.
	// X-alert-noun (runner grant, 2026-12-05): 45,000 → 45,127 B, measured 45,127 B (+127 B): ResultsPanel mounts the Create alert bar only while create-alert is in the URL, loaded only then.
	// X-dra-results-rows (runner §2.26, 2026-12-06): 45,126 → 45,221 B, measured 45,221 B (+95 B, after one trim round): the panel
	// ending at the x-large overlay drawer's edge (DR-a-19), the row's narrow-tier actions rule (DR-a-10) and the arrow (DR-a-11).
	// X-cards-raw-name (builder §2.26, 2026-12-08): 45,221 → 45,222 B, measured 45,222 B (+1 B): the bundler's module
	// order after the card list's static import of the row actions, which this chunk shares.
	// X-rowactions-arrowdown (builder §2.26, 2026-12-09): 45,222 → 45,268 B, measured 45,268 B (+46 B): ArrowDown on the
	// row's menu placeholder opens the menu before its chunk loads.
	// X-ctl-geometry (runner §2.26, 2026-12-11): 45,268 → 45,286 B, measured 45,286 B (+18 B, after one trim round): the shared
	// row's actions on the dense control token and 44 px tall under a coarse pointer (I23, P8).
	// X-search-pattern-refused-message (runner §2.26, 2026-12-12): 45,286 → 45,489 B, measured 45,489 B (+203 B): the
	// en and zh message that names the trigram setting when the API refuses a pattern search (`regex_off`).
	// X-results-retry-regex-off (runner §2.26, 2026-12-12): 45,489 → 45,524 B, measured 45,524 B (+35 B): the
	// results banner offers no Retry when the API refuses a pattern search because the setting is off.
	// X-results-regex-off-settle (runner §2.26 grant, 2026-12-12): 45,524 → 45,590 B, measured 45,590 B
	// (+66 B): that refusal isn't settled, so the same query submitted again runs again, and the load-more
	// footer says pattern searches are off, with no Retry and focus on its words.
	// X-aud-search-tz (runner §2.26 grant, 2026-12-13): 45,590 → 45,819 B, measured 45,819 B (+229 B): every
	// search request sends the display time zone's UTC offset as `tz` (query/zone.ts, read per request),
	// so `time:` matches the hours the rows show (audit F-023).
	// X-va-results-list (runner grant, 2026-12-23): 45,842 → 48,270 B, measured 48,270 B (+2,428 B): the page scrolls
	// the rows, still virtualised, and keeps the reader's place; the toolbar and filter rail stay on screen;
	// rows that cut no fact, two lines in a narrow Compact row, and rows that grow with the text.
	// X-va-results-list-b (runner grant, 2026-12-23): 48,270 → 48,330 B, measured 48,330 B (+60 B): the same, and
	// grouped rows that keep their facts beside the drawer.
	// X-va-table-end (runner grant, 2026-12-24): 48,330 → 48,595 B, measured 48,595 B (+265 B, after one trim round): the
	// foot both views share, Table's in its box, and hover actions down to the title's end at large text.
	// X-search-recheck-line (runner grant, 2026-12-24): 48,347 (main, with Vite 8.4.5) → 48,476 B, measured 48,476 B (+129 B): the line that says
	// stored torrents are being checked again changes only with a new query's rows or without rows, and is read again with each search.
	// X-va-page-frame-a (runner, 2026-12-25): 48,476 → 48,488 B, measured 48,485 B (+9 B): chunk names.
	// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 48,488 → 48,726 B, measured 48,714 B (+233 B): what to do when a part can't load.
	// 127 B of it is one small chunk that several views share, counted in each.
	entry('Search results (lazy)', resultsFirst, '48820 B'),
	// RX-2 (runner §2.26): the query bar's lazy part (Live, the editor and the tokenizer, and what only
	// they load), gated from now on at measured + 32 B: 22,517 B on main, 22,875 B with the pattern token,
	// the caret-in-a-pattern check autocomplete and the error line share, and the held error (+358 B).
	// A URL with a query engages it at once.
	entry('Search query bar (lazy)', engagedSearch, '23260 B'),
	// X-shell-home (runner r14): measured 2.704 KB (the chunk, with the modules only it reaches), rounded up to 0.01 KB. The home loads on the results path too (the page's Promise.all), so every entry that loads after the results counts it as already loaded.
	// runner §2.26 (X-hidden-count): 2.71 → 2.72 KB, measured 2,717 B: "Search {count} searchable
	// torrents" (en, zh).
	// X-shell-home-help-link (runner, step 0 on #1225): 2.72 → 2.85 KB, measured 2,849 B: the
	// "New here? Help explains each screen." link (en, zh).
	// RX-2 (runner §2.26): 2,849 → 2,906 B measured (+57 B): the results store this chunk carries keeps a
	// search's `stopped` seconds and marks its count "≈". Limit at measured + 32 B.
	// X-setup-vpn-first (runner grant, 2026-12-27: measured + 100 B): 3,020 → 3,297 B, measured 3,197 B: it says that crawling waits for the answer.
	entry('Search home (lazy)', homeLazy, '3297 B'),
	// X-va-results-list (runner grant, 2026-12-23): 3,400 → 3,830 B, measured 3,830 B (3,215 B on main): `pinBars`, which
	// measures what is pinned, loads with the keys, after the rows.
	entry('Search results key commands (on demand)', resultsKeysLazy, '3930 B'),
	// Over the 15 KB target (§10.1; runner, 2026-10-24: 16.8 KB). The self-review added Release year,
	// the unavailable and stale-lease states, the staged-count announcement and day-snapped brushes.
	// The FacetRail chunk is 9.9 KB, the host 3.1 KB, facets.css 0.9 KB, Checkbox and input 1.1 KB.
	entry('Search recovery counts (on demand)', recoverLazy, '850 B'),
	// runner 2026-11-01 (§2.26, FX-1/B2): the shared EmptyState primitive now ships in this
	// cold-start-only chunk; net first-view savings elsewhere (Discover -1.55 KB, Logs -1.45 KB,
	// Alerts -1.58 KB, drawer -0.23 KB).
	// X-index-ready-partial (runner §2.26, 2026-11-30): 4.1 → 4.16 KB, measured 4,100 B: the loading banner
	// and its crawler follow, with headroom.
	// RX-2 (runner §2.26): 4,116 → 4,401 B measured (+285 B): the "Stopped after {seconds} s" banner,
	// its formatted seconds and its two messages (en, zh). Limit at measured + 26 B (the limit set at
	// 4,395 + 32 B before the zh wording changed).
	// X-dra-search-toolbar (runner §2.26, 2026-12-06): 4,427 → 4,637 B, measured 4,637 B (+210 B):
	// the banner's "in all" and its full screen-reader sentence (en, zh), DR-a-05.
	// X-aud-search-tz (runner §2.26 grant, 2026-12-13): 4,637 → 4,639 B, measured 4,639 B (+2 B): the
	// shared search modules' change for the display zone's offset as `tz` (no banner code changed).
	// X-search-recheck-line (runner grant, 2026-12-24): 4,631 (main, with Vite 8.4.5) → 5,449 B, measured 5,449 B (+818 B): Insights' two sentences
	// about it (en, zh) and their percentage.
	// X-va-page-frame-a (runner grant, 2026-12-25): 5,449 → 5,580 B, measured 5,574 B (+125 B): an illustration that can't load leaves
	// no frame, and whether they're off is a part shared with the state screen.
	entry('Search index-state banners (on demand)', indexStateLazy, '5680 B'),
	// X-search-style-retry (runner §2.26): 600 → 603 B, as measured (+3 B): Vite 8.4.5's chunks.
	entry('Search Block settle (on demand)', settleLazy, '710 B'),
	// X-zero-rescue: measured 2,162 B (the chunk with the modules only it reaches), rounded up to 0.01 KB.
	entry('Search zero-result rescue (on demand)', rescueLazy, '2270 B'),
	// runner §2.26, SRC-17: the Source facet and Show unverified (16,800 B → 17,696 B, the measured 831 B over rounded up to 64 B).
	// X-labels (runner §2.26): 17,635 → 18,825 B, the value names (codecs, HDR, languages, types),
	// and Find matching the code as well as the label (review).
	// X-facet-group-case (runner §2.26): 18,825 → 18,848 B, the release group's server label
	// (`label` through valueLabel and groupLabel in label-release, and TermGroup's labelOf).
	// X-group-chip-label (runner §2.26): 18,843 → 18,856 B, facets.svelte.ts keeping each response's
	// group labels for the query chips.
	// runner §2.26, X-facet-exclude-fill: 18,856 → 18,958 B, the filled exclude icon (measured, limit rounded up to 64 B).
	// X-row-rail (runner §2.26, 2026-11-28): 19.01 KB → 20,200 B (the ceiling), measured 20,176 B (+1.2 kB): the reorder, presets without counts, typed From and To dates and the badge-filter listener.
	// RX-2 (runner §2.26): 20,176 → 20,234 B measured (+58 B): counts made under a `/…/` term that ran
	// out of time show with "≈" (`stopped` read once where the response is stored). Limit at measured + 32 B.
	// X-charts (runner §2.26, flagged to the owner §2.19): 20,266 → 20,669 B, measured 20,669 B (+403 B): the
	// Discovered histogram's "Earlier" edge bin (`leadIsEdge`) and the shared tick picker that keeps edge
	// labels apart, with the label's en and zh text. First view unchanged.
	// X-results-retry-regex-off (runner §2.26, 2026-12-12): 20,669 → 20,704 B, measured 20,704 B (+35 B): no
	// facets error banner when the API refuses a pattern search because the setting is off (the results
	// banner already says so).
	// X-results-regex-off-settle (runner §2.26 grant, 2026-12-12): 20,704 → 20,717 B, measured 20,717 B
	// (+13 B): no counts either for that refusal, since the rail still holds the last query's.
	// X-facets-regex-off-settle (runner §2.26 grant, 2026-12-12): 20,717 → 20,775 B, measured 20,775 B
	// (+58 B): the facets store doesn't settle that refusal either, so the next request for the same
	// query runs again, and focus on a control in the rail moves to the rail when the rail empties for it.
	// X-facetshost-resubmit (runner §2.26 grant, 2026-12-12): 20,775 → 20,843 B, measured 20,843 B
	// (+68 B): a resubmit of the shown query asks again for counts refused that way, the rail focus
	// lands on is a group named Filters with the token ring (also after a Retry before any counts),
	// and the bottom sheet's Show N results shows no count for a refused staged query.
	// X-facets-live-stale-count (runner §2.26 grant, 2026-12-12): 20,843 → 20,848 B, measured 20,848 B
	// (+5 B): Show N results counts the live counts too only once they're in with no error, so it
	// never shows another query's total.
	// X-aud-search-tz (runner §2.26 grant, 2026-12-13): 20,848 → 20,858 B, measured 20,858 B (+10 B): the
	// facets request sends the display time zone's UTC offset as `tz`.
	entry('Facet rail (lazy)', facetsLazy, '20875 B'),
	// runner, 2026-10-31, S-search-5: +0.2 KB for the View and Select controls and their messages;
	// still under the 45 KB per-view cap (§10.1).
	// runner, 2026-10-31, X-build-stable-name (§2.26): SHA in version literal varies gzip ±few B; was 4,593–4,603 B on main
	// X-alert-search-headroom: 4.65 → 4.6 KB. Save search's preload list moved to save-dialog.ts
	// (−0.31 KB); measured 4.29 KB. Import the dialog only through save-dialog.ts.
	// GS-5 (runner §2.26): 4.6 → 5.01 KB, the Group versions switch (twice: among the controls, and in
	// More whenever the toolbar is too narrow for it, a container query), its note and the URL write
	// with Back.
	// runner §2.26 (X-hidden-count): 5.02 → 5.60 KB, measured 5,590 B: "N hidden by filters · Show"
	// and its narrow form "N filtered · Show", its request (POST /search/hidden, after the rows render,
	// aborted by a newer query), its messages, and the container queries that keep it from moving
	// anything (toolbar.css).
	// runner §2.26 (X-hidden-count-grouped): 5.60 → 5.65 KB, measured 5,647 B: the grouped count's own
	// note rule (a class from the count's kind, and its container queries in toolbar.css).
	// runner §2.26 (X-hidden-count-drawer-wrap): 5.65 → 5.66 KB, measured 5,658 B: the toolbar's
	// 43rem step (Select and Save into More, a container query in toolbar.css) that keeps the longest
	// count from wrapping the toolbar where the drawer narrows it.
	// X-dra-search-toolbar (runner §2.26, 2026-12-06): 5.66 KB → 5,808 B, measured 5,808 B (+148 B):
	// the toolbar row's button-height rule (DR-a-02) and the two-line layout below 360 px (DR-a-08).
	// X-aud-search-tz (runner §2.26 grant, 2026-12-13): 5,808 → 5,814 B, measured 5,814 B (+6 B): the
	// hidden count's request sends the display time zone's UTC offset as `tz`.
	// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 5,831 → 5,868 B, measured 5,856 B: the Filters button as tall as its neighbours, and the sort at 320 px.
	entry('Results toolbar (lazy)', toolbarLazy, '5960 B'),
	// X-ui-guards (runner §2.26): 2,938 → 2,576 B with Bold icons (its glyphs moved to the results
	// chunk); the limit falls to the measured size, rounded up at 0.01 kB, so the bytes aren't respent.
	// GS-5 (runner §2.26): +1 B of shared-chunk noise (no live-banner code changed), rounded up to 0.01 KB.
	// RX-2 (runner §2.26): 2,589 → 2,596 B measured (+7 B): the "N new results" probe says nothing
	// for a search whose pattern ran out of time (its count can be too high). Limit at measured + 32 B.
	// X-va-results-list-b (runner grant, 2026-12-23): 2,628 → 2,644 B, measured 2,644 B (+16 B): the banner stays when
	// the details drawer closes.
	entry('Search live banner (lazy)', liveLazy, '2710 B'),
	// Raised by the runner (§2.26): +21 B from the chunk re-split when /logs was added (S-logs-1).
	// runner §2.26, SRC-17: the Unverified badge on a card (8,300 B → 8,364 B; measured 5 B over).
	// X-ui-guards (runner §2.26): 8,303 → 7,965 B with Bold icons, as the live banner; rounded up at 0.01 kB.
	// X-labels (runner §2.26): 7,963 → 8,007 B, the composition text in lower case.
	// X-facet-group-case (runner §2.18 port): main measures up to 8,012 B (build wobble;
	// X-web-build-determinism).
	// X-web-build-determinism (runner §2.26): 7,998 B with stable names (7,992 B with content hashes).
	// GS-5 (runner §2.26): 8.01 → 8.15 KB, a grouped card's "+N other versions" fact.
	// X-import-verified-no (runner §2.26): 8.15 → 8.17 KB, measured 8,162 B (+12 B): the Imported badge and its help.
	// X-row-rail (runner §2.26, 2026-11-28): 8.17 KB → 8,960 B, measured 8,929 B (+0.42 kB): the row chunk, counted here because the card imports its helpers; one shared chunk, not copied (checked).
	entry('Search cards (lazy)', cardsLazy, '8960 B'),
	// X-row-rail (runner §2.26, 2026-11-28): 6.5 KB → 6,784 B, measured 6,725 B (+0.40 kB): the row chunk, as the cards.
	// X-va-results-list (runner grant, 2026-12-23): 6,784 → 6,801 B, measured 6,801 B (6,726 B on main): the row chunk.
	// X-va-table-end (runner's under-100 B rule, 2026-12-24): 6,801 → 6,859 B, measured 6,859 B (+58 B): what follows the last
	// row is in the table's box.
	entry('Search table mode (on demand)', tableLazy, '6960 B'),
	// GS-5: measured 3.01 KB (the rows, their logic, styles and messages), rounded up to 0.01 KB.
	// X-gs-followups (runner §2.26): 3.02 → 3.05 KB, measured 3,044 B (+37 B): Show all's group
	// total and its no-number wording.
	// X-gs-followups-2 (runner §2.26): 3.05 → 3.08 KB, measured 3,078 B: the check that a siblings
	// answer is about the torrent asked for.
	// X-va-table-end (runner's under-100 B rule, 2026-12-24): 3,080 → 3,129 B, measured 3,129 B (+49 B): Compact names keep their ends.
	entry('Search collapse rows (on demand)', collapseLazy, '3230 B'),
	entry('Search column chooser (on demand)', chooserLazy, '3.4 KB'),
	entry('Search bulk bar (on demand)', bulkLazy, '3.7 KB'),
	entry('Search row checkboxes (on demand)', pickLazy, '1790 B'),
	entry('Search assist (on demand)', assistLazy, '6.59 KB'),
	// zh strings inlined (H-zh); runner §2.26. 1.64 → 1.75 KB, no meaning trimmed further.
	entry('Natural phrasing (on demand)', naturalLazy, '1810 B'),
	// X-labels (runner §2.26): 5,673 → 8,430 B, the 48 field labels and the value names ("Yes"/"No"
	// for flags, review); the value names are
	// shared with the Facet rail, which Search has loaded first, so loading them lazily saved nobody
	// anything and grew five entries.
	// X-page-frame (runner §2.26): 8.43 → 8.44 KB, measured 8,432 B.
	// X-facet-group-case (runner §2.26): +11 B, valueLabel's optional `label` argument in
	// label-release, which the Builder shares with the Facet rail.
	entry('Builder (on demand)', builderLazy, '8490 B'),
	// X-detail-headroom: the settings subscription (L3's visibility revalidation) and its event client
	// load on demand, from visibility-events.ts, so they are no longer in this first view.
	// X-detail-headroom: detail.css is split so each entry carries only its own rules: host.css (drawer
	// only), page.css (/t only), raw.css (RawViewer, dev route only). Keep page, host and raw rules out
	// of detail.css, and don't import `$lib/state/events.svelte` or `$lib/keys` from the first view
	// (visibility.ts and commands.ts are the only doors).
	// runner §2.26, S-send: Send to client, the §10.5 primary action (+~0.16 KB)
	// runner §2.26, SRC-17: "Found by" in the drawer (27,400 B → 27,976 B; measured 551 B over, rounded up to 64 B).
	// RP-6: +4 B after merging main (measured 27,980 B; nothing of the drawer's changed, so the chunk
	// hashes in its imports moved by a few bytes). Runner to confirm.
	// ENR-8: one dynamic import for the adult-enrichment section (§2.26, runner).
	// ENR-13: one dynamic import for the identified-as section (§2.26, runner): 28,064 B -> 28,128 B.
	// X-auth-early-401 (runner §2.26): the early-401 replay in the shared API client: 28,133 B
	// measured, rounded up to the next 0.01 KB.
	// X-safety-toggles (runner §2.26): 28.14 → 28.15 KB, measured 28,141 B: chunk-hash and gzip
	// drift, with no change to the drawer's code.
	// X-labels (runner §2.26): 28,141 → 28,304 B, "DHT" and the importers' names for Found by.
	// X-gs-followups-2 (runner §2.26): 28.31 → 28.27 KB, measured 28,269 B (−35 B): Parsed hides
	// quietly on a withheld answer, and Show all leaves a one-line ask on the drawer's host; the
	// focus step itself is in Related, which loads on demand.
	// X-detail-attributes-ui (runner §2.26): 28.27 → 28,352 B, measured 28,301 B (+32 B: the attributes and level props and
	// the larger message barrel); rounded up to 64 B.
	// X-dra-results-rows (runner §2.26, 2026-12-06): 28,352 → 28,476 B, measured 28,476 B (+124 B, after one trim round): the
	// x-large overlay starts below the measured results toolbar (DR-a-19).
	// The drawer's stated budget (docs/architecture.md §10.1, runner/standards.md) still reads 15 KB; the
	// runner's records PR restates it to 28.5 KB (§2.26, X-crfix-ci-tests TEST-05). This gate is the figure.
	// X-va-results-list (runner grant, 2026-12-23): 28,864 → 28,879 B, measured 28,879 B (+15 B): the drawer stays in the
	// window beside a page that scrolls.
	// X-va-results-list-b (runner grant, 2026-12-23): 28,879 → 28,880 B, measured 28,880 B (+1 B): chunk names.
	// X-va-dialogs (runner grant, 2026-12-23): 28,880 → 29,003 B, measured 29,003 B: the same modal changes
	// as Settings companions parts.
	// X-search-style-retry (runner §2.26): 29,003 → 29,027 B, as measured (+24 B): Vite 8.4.5's chunks.
	// X-va-page-frame-a (runner grant, 2026-12-25): 29,027 → 29,048 B, measured 29,040 B (+13 B): the words the drawer and the page share.
	// X-va-page-frame-b (runner's under-40 B rule, 2026-12-25): 29,048 → 29,064 B, measured 29,056 B (+16 B): the box around what follows the summary.
	// X-verify-opened-first (runner grant, 2026-12-25): 29,064 → 29,082 B, CI measured 29,070 B (+28 B from this change): it
	// tells the server that a torrent was opened.
	// X-open-means-open (runner grant, 2026-12-26): 29,082 → 29,102 B, 29,090 B expected in CI (+20 B): an opening that never
	// showed its torrent is said again on a reload.
	// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 29,102 → 29,390 B, measured 29,378 B (+288 B): what to do when a part can't load.
	// 127 B of it is one small chunk that several views share, counted in each.
	// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 29,390 → 29,469 B, measured 29,457 B: the drawer's gap, the padding checkbox and the bars in forced colours.
	entry('Detail drawer (own JS + CSS)', drawerView, '29560 B'),
	// Raised by the runner (§2.26): +~40 B gzip noise from re-hashed chunk names, no code change in the route (#275).
	// Raised by the runner (§2.26): +35 B from the chunk re-split when /logs was added (S-logs-1).
	// runner §2.26, S-send: Send to client, the §10.5 primary action (+~0.16 KB)
	// runner §2.26, FX-5 incl. review fixes: I2 connecting glyph (+~0.15 KB, StatusPill) / I1 tree height + P4 parsed rows (+~0.13 KB)
	// runner §2.26 2026-11-01: not /t code (#357 adds 0 B here). CI's build version carries the commit
	// SHA, which changes the app id and chunk names /t imports; the same source measured 21,115–21,144 B
	// across SHAs. 21.14 → 21.20 KB.
	// runner §2.26, SRC-17: "Found by" on the full page (21,200 B → 21,776 B; measured 565 B over, rounded up to 64 B).
	// LEGAL-1 (runner §2.26): +64 B for the Legal Notice gate in the shared clients (measured
	// 21,795 B, residue 19 B, rounded up to 64 B).
	// ENR-8: one dynamic import for the adult-enrichment section (§2.26, runner).
	// ENR-13: the same import (§2.26, runner): 21,904 B -> 21,952 B.
	// X-auth-early-401 (runner §2.26): the same replay: 21,967 B measured locally, 21,971 B in CI
	// (its build SHA moves the chunk names), rounded up to the next 0.01 KB.
	// X-labels (runner §2.26): 21,979 → 22,129 B, as the drawer.
	// GS-4 (runner §2.26): 15.48 → 15.69 KB, measured 15,682 B: the Related section's mount (its
	// placeholder and the dynamic import); the section itself is on demand.
	// X-gs-followups (runner §2.26): 15.69 → 15.71 KB, measured 15,705 B (+18 B, no /t code: the
	// shared message barrel and chunk names moved; Settings and Welcome moved by +9 and −2 B too).
	// X-detail-attributes-ui (runner §2.26): 15.71 KB → 15,744 B, measured 15,718 B (+13 B, the message barrel); rounded up to 64 B.
	// X-row-rail (runner §2.26, 2026-11-28): 15,744 → 15,808 B, measured 15,748 B (+4 B), rounded up to 64 B.
	// X-va-page-frame-a (runner grant, 2026-12-25): 16,192 → 16,344 B, measured 16,336 B (+144 B): the page of a torrent that isn't there loads
	// on demand, in the page's place.
	// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 16,344 → 16,520 B, measured 16,508 B (+168 B): what to do when a part can't load.
	// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 16,520 → 16,566 B, measured 16,554 B: as the drawer.
	routeEntry('/t/[hash] route (own JS + CSS)', torrentView, '16660 B'),
	// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 51,493 → 51,527 B, measured 51,515 B (+69 B): what to do when a part can't load.
	entry(
		'Detail sections (on demand)',
		[
			...new Set([...ownChunk(DRAWER, detailLazy, true), ...onDemandOf('/t/[hash]', detailLazy)])
		].filter(
			(f) =>
				!adultSection.includes(f) &&
				!identifiedSection.includes(f) &&
				!relatedSection.includes(f) &&
				!menuOnly.includes(f) &&
				!actionsMenu.includes(f) &&
				!onDemandOf('/t/[hash]', torrentMissing).includes(f)
		),
		// X-web-followups-1124 (a raise for the runner's §2.26 call): 47.44 → 47.52 KB, measured 47,514 B (+81 B): VirtualList
		// keeps a focused row active through a new resetKey.
		// X-gs-followups: 47.87 → 47.44 KB, measured 47,433 B. Related no longer imports open.ts (the
		// drawer hands it the open function), and the siblings loader Parsed and Related now share
		// counts in Related's entry. Earlier, GS-4 (runner §2.26): 47.49 → 47.87 KB for that import.
		// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 51,527 → 51,590 B, measured 51,578 B: the padding checkbox and the bars in forced colours.
		// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 51,590 → 51,610 B, measured 51,598 B: grouped small numbers.
		'51710 B' // X-va-dialogs (runner grant, 2026-12-23): 51,370 → 51,493 B, measured 51,493 B: the same modal changes as Settings companions parts. Earlier: X-va-results-list (runner grant, 2026-12-23): 51,137 → 51,370 B, measured 51,370 B (51,117 B on main): the file tree's list takes a page-scroll module (it passes none). Earlier: runner §2.26, X-dra-blockers: measured 51,105 B with the stacked tracker rows and focusable scroller, + 32 B (was 50,720 B). Earlier: X-crfix-web (runner §2.26, 2026-12-05): +87 B measured, the slow retry of a rejected /events stream (WEBCORE-03) in the shared events chunk; was 50,624 B. Earlier: X-detail-attributes-ui (runner §2.26): 47.52 KB → 50,624 B, measured 50,577 B (+3.0 kB: the Release list with Compare's shared label tables and messages, so both views word a torrent alike; the list's own formatters and 16 service names are about 0.2 kB of it); rounded up to 64 B. Earlier: X-labels (runner §2.26): 38,605 → 38,811 B, Found by in Differences and the composition text. Earlier: runner §2.26, SRC-17: the claim differences load here (37,520 B → 38,608 B; measured 1.04 kB over, rounded up to 64 B). Earlier: runner FX-5 incl. review fixes §2.26: 37.31 → 37.52 (I1 tree height + P4 parsed rows, +~0.2 KB). Earlier: runner 2026-11-01 (§2.26, FX-1): +4 B chunk reshuffle. Owner ruling, 2026-10-30: see the Alerts entries. Runner, 2026-11-01, X-detail-headroom
		// (§2.26): the event client and SSE (visibility-events.ts) moved here from the drawer and /t
		// first views (-2.2 KB each). Alone they compress worse (+0.25 KB net here), and the magnet
		// error toasts add ~0.17 KB. Was 34.5 KB.
	),
	// X-va-page-frame-a: with the full-page state screen it shows.
	entry('Torrent that is gone (on demand)', onDemandOf('/t/[hash]', torrentMissing), '3296 B'),
	// ENR-8: the adult-enrichment section, loaded on demand and only when the API sent the field.
	// Measured 1,530 B; limit = measured + 10%, rounded.
	entry('Detail adult-enrichment section (on demand)', adultSection, '1730 B'),
	// ENR-13: the "Identified as" section, on demand and only when the API sent the field. Measured 1,830 B; limit = measured + at most 10%, rounded up to 100 B.
	entry(
		'Detail actions menu (on demand)',
		requireMeasuredJs('Detail actions menu (on demand)', actionsMenu),
		'890 B'
	),
	entry('Detail identified-as section (on demand)', identifiedSection, '2940 B'),
	// GS-4: the Related section (its lists, Compare these and its CSS), on demand. Measured 5,370 B;
	// limit = measured + at most 10%, rounded to 100 B.
	// X-gs-followups (runner §2.26): 5.4 → 5.61 KB, measured 5,604 B (+252 B): the siblings loader
	// it now shares with Parsed (one request, the kept answer, the abort) moved here from Detail
	// sections (−431 B there), so the two together are 179 B smaller.
	// X-gs-followups-2 (runner §2.26): 5.61 → 5.74 KB, measured 5,734 B (+130 B): Related takes
	// focus on mount when Show all asked for it, hands it to the drawer's title when the answer is
	// withheld, and the siblings loader's per-listener guard and read refresh of a kept answer.
	entry('Detail Related section (on demand)', relatedSection, '5790 B'),
	// The four stage pages (S-insights-2) are one route file and one lazy component, so one entry
	// measures them all. uPlot loads with the first chart, after first paint, and has its own entry.
	routeEntry(
		'Insights stage pages (own JS + CSS)',
		own('/insights/[stage]', { onDemand: stageLazy }),
		// X-labels (runner §2.26): 39,440 → 40,848 B: the glossary type names (927 B) and the plugin-name table
		// (287 B), which goes when the API sends plugin names (queued by the runner).
		// X-page-frame (runner §2.26): 40.85 → 40.98 KB, measured 40,975 B, for the shared h1 class string.
		// X-insights-source-names: 40,975 → 40,655 B, the plugin-name table gone (the API sends names).
		// X-insights-story-stages (runner §2.26, flagged to the owner §2.19): 40.66 → 41.12 KB, the one-reading
		// sentence (~145 B), the auto-fit KPI row (~140 B), the Harvested time-base line and, after the
		// review, the row's shrink to 9.5 rem and the harvested chart's own time base (~61 B together).
		// X-vpn-bind-ui (runner §2.26): 30.85 → 30.86 KB, measured 30,856 B: shared-chunk drift from the
		// overview's VPN-down line.
		// X-charts (runner §2.26, flagged to the owner §2.19): 30.95 → 31.35 KB, measured 31,350 B (+400 B): the
		// line chart's time-axis padding, day-tick labels and product font, and the histogram's tick picker
		// and "Earlier" edge-bin gap; LinkedBars' own bar colour comes along.
		// X-search-style-retry (runner §2.26): 31,872 → 31,884 B, as measured (+12 B): Vite 8.4.5's chunks.
		// X-va-insights-phone (runner grant, 2026-12-24 and 25): 31,884 → 32,806 B, measured 32,806 B (+922 B): the overview's range
		// bar, "so far", the previous period, one line for what isn't measured, and a bar and rows that wrap at large text;
		// the line chart's setup moved out.
		'32806 B'
	),
	// X-insights-story-stages (runner §2.26): the overview's first view, `/insights`: its own JS and CSS,
	// the panels that mount after first paint included. uPlot, the print layout (loaded after mount) and
	// the privacy banner have entries of their own. Measured on the merged tree, 65.03 kB (62.75 kB on
	// main before X-insights-story, 65.01 kB after it).
	// UX-start: 48.3 -> 48.512 KB, measured 48,507 B: the first-hour pipeline replaces the charts, plus its strings.
	routeEntry(
		'Insights overview (own JS + CSS)',
		own('/insights', {
			onDemand: [/uplot/i, /charts\/lineOptions/, /insights\/print\/PrintReport/, /privacy\/door/]
		}),
		// X-vpn-bind-ui (runner §2.26): 48.512 → 49.11 KB, measured 49,103 B: the VPN-down line and its
		// six plain reasons (en and zh) and `vpn.ts`. Then 49.11 → 49.25 KB (flagged), measured 49,244 B:
		// the VPN-down health sentence and stale banner (en and zh) and the hold-aware refetch.
		// X-crfix-web (runner §2.26, 2026-12-05): +131 B measured, the slow retry of a rejected /events stream (WEBCORE-03) in the shared events chunk.
		// X-charts (runner §2.26, flagged to the owner §2.19): 49.47 → 49.68 KB, measured 49,677 B (+207 B): the
		// sorted loss bars, category-coloured segment bars, the funnel's single conversion note and the
		// segments' adult-exclusion note (en and zh).
		// X-vpn-weak-host-check (runner §2.26, 2026-12-12T10:05Z): 49.68 KB → 49,920 B, measured 49,858 B
		// (+181 B): the VPN-down reasons for Windows' weak-host send or forwarding and for an unreadable
		// host model (en and zh) in `vpn.ts`; rounded up to 64 B.
		// X-core-gate-progress-ui (runner §2.26, 2026-12-19): 49,920 B → 50,432 B, measured 50,412 B
		// (+554 B): the core re-judge's two sentences, its stuck and report lines (en and zh) and
		// their branch in `Exceptions.svelte`; rounded up to 64 B.
		// X-core-gate-stuck-copy (runner §2.26, 2026-12-20): 50,432 → 50,560 B, measured 50,459 B
		// (with the review round): "No action needed." as its own line, left out while the re-judge is stuck (en and zh).
		// X-sec-SD-01 (runner §2.26): 51,072 → 51,136 B, measured 51,083 B: a refused download opens as a page.
		// X-va-insights-phone (runner grant, 2026-12-24): 51,136 → 51,381 B, measured 51,381 B (+245 B): the one-row bar on
		// narrow screens and "so far"; the line chart's setup moved out.
		// Then (runner grant, 2026-12-25) 51,381 → 51,712 B, measured 51,712 B with Vite 8.4.5: the same, and a failed Pause says so in
		// the row that stays.
		// X-va-page-frame-a (runner grant, 2026-12-25): 51,712 → 51,770 B, measured 51,762 B (+50 B): as the index-state banners.
		// X-va-page-frame (runner grant, 2026-12-25): 51,770 → 51,844 B, measured 51,833 B: the shared header and its title.
		// X-va-large-text (runner grant, 2026-12-26): 51,844 → 51,895 B, measured 51,883 B (+52 B): the key figures go to one column when one wouldn’t fit in half the width.
		// X-dr-small-a (runner grant, 2026-12-26: measured + 12 B): 51,895 → 51,948 B, measured 51,936 B: the bars in forced colours.
		// X-dr-small-b (runner grant, 2026-12-26: measured + 12 B): 51,948 → 51,994 B, measured 51,982 B: left-aligned links, contractions and grouped small numbers.
		// X-va-insights-phone-b (runner grant, 2026-12-26: measured + 100 B): 52,080 → 52,238 B, measured 52,138 B: one row of five tiles
		// in place of two rows, and Health beside Pause.
		// X-setup-vpn-first (runner grant, 2026-12-27: measured + 100 B): 52,238 → 52,739 B, measured 52,639 B: it says that crawling waits, not "Paused".
		'52739 B'
	),
	entry(
		'Insights stage charts (uPlot, on demand)',
		onDemandOf('/insights/[stage]', stageLazy),
		// X-va-insights-phone (runner grant, 2026-12-24): 24,200 → 25,528 B, measured 25,528 B with Vite 8.4.5: the line chart's setup
		// (lineOptions.ts) loads with uPlot instead of with the page, plus the band, "so far" and the narrow layout.
		'25630 B'
	),
	// The first-run wizard (S-wizard): /welcome's first view is the auth check, the shell and the
	// progress list. Each step is a dynamic import made when it opens, so the first view stops at
	// them and "Wizard steps (on demand)" gates what they bring, the Settings engine's parts among
	// them. Limits: measured + 10%. Part 2 (S-wizard-2) adds the download client's cards and the
	// rule-pack step's flow, which load with their steps: 32.97 -> 48.74 KB, limit 53.6 KB.
	// Measures differ: "Welcome route" is in the stream measure (X-size-own-modules), "Wizard steps"
	// and "Blocklist wizard step" in the per-file one, so their figures don't add up.
	// UX-start: 12.08 -> 12.18 KB, measured 12,165 B: the new how-it-works text, and the lazy load of the live counts.
	// X-flake-welcome-cls (runner grant, 2026-12-06): 12.18 KB → 12,246 B, measured 12,246 B (+66 B): the
	// wizard waits for the font (2 s cap) before it mounts.
	// X-welcome-network-step: 12,246 -> 12,316 B (+70 B): the shell's slot for what a step puts below its buttons.
	// X-setup-vpn-first (runner grant, 2026-12-27: measured + 100 B): 12,672 → 13,355 B, measured 13,255 B: the question before the first crawl, and what the wizard says while it waits.
	routeEntry('Welcome route (own JS + CSS)', wizardFirst, '13355 B'),
	// runner §2.26, UP-1: measured 53603 B, the watch labels.
	// X-session-draft-keep (runner §2.26): 53.7 → 54.4 KB, measured 54.32: the wizard embeds
	// SettingsForm, so it carries that code too, until X-settings-leave-guard-split.
	// UX-start: 54.4 -> 55.488 KB, measured 55,446 B: the live counts (LiveCounts and the events client they
	// read) load with the steps after "How it works".
	// X-vpn-bind-ui (runner §2.26): 55.488 → 55.55 KB, measured 55,542 B: the shared SettingField's set note.
	// X-crfix-companions part 2 (runner §2.26): 55.55 → 57.25 KB, measured 57.07 kB (+1.56 kB): the
	// qBittorrent step's downloads folder (CMP-02), its sentences and the field it imports.
	// X-sec-S7-01-04 (runner §2.26): 57.25 -> 58.62 KB, measured 58,612 B: the download client's card
	// gains the plain-http choice and its messages, and the cards load with the wizard's steps.
	// X-welcome-network-step (runner §2.26): 58.62 -> 58.93 KB, measured 58,926 B (+314 B): the Network step
	// sizes its answer and address lines with every text they can show, so the answer moves nothing below it.
	// X-first-run (runner §2.26): 58.93 -> 60.91 KB, measured 60,901 B: the Network step's safety
	// lead, the forwarding disclosure and the Done step's What happens next panel with its guide links; the
	// bytes are their en and zh text. First view and Welcome unchanged.
	// X-sec-S7-15b (runner §2.26): 60.91 -> 60.97 KB, measured 60,970 B (+69 B): the client card's
	// address help for a saved password, in en and zh.
	// + the install sandbox notice (X-sec-S6-16): 60.97 → 62.24 KB, measured 61.99 kB.
	// + the listener steps on the client cards (X-sec-S6-18b, runner §2.26): 62.24 → 63.96 KB,
	// measured 63.71 kB.
	// + the listener refusal's longer sentence (X-sec-SD-14): 63.96 → 63.98 KB, measured 63.97 kB.
	// X-cmp-first-start (runner grant, 2026-12-25): 63.98 KB → 64,494 B, measured 64,482 B: the qBittorrent
	// step loads why a start failed, and offers to try again.
	// X-part-missing (runner grant, 2026-12-26: measured + 12 B): 64,494 → 64,643 B, measured 64,631 B (+173 B): what to do when a part can't load.
	// X-part-missing-b (runner grant, 2026-12-26: measured + 12 B): 64,643 → 64,703 B, measured 64,691 B (+60 B): what to do when a part can't load.
	// X-cmp-first-start-b (runner grant, 2026-12-26: measured + 12 B): 64,703 → 64,726 B, measured 64,714 B: the
	// two codes for programs that can't run.
	// X-cmp-service-folder (runner grant, 2026-12-26): 64,726 → 64,901 B, measured 64,889 B: the notice, and its line when it can't load.
	// X-setup-vpn-first (runner grant, 2026-12-27: measured + 100 B): 65,000 → 65,251 B, measured 65,151 B: the Network step says that its check waits.
	// X-source-says-listener (runner grant, 2026-12-27: measured + 100 B): 65,251 → 65,938 B, measured 65,838 B: the listener steps are a chunk of their own, shared with Sources.
	entry('Wizard steps (on demand)', wizardLazy, '65938 B'),
	// X-setup-vpn-first: the question, the restart its answer can need, and why the VPN holds the crawl.
	// Limit: measured 10,799 B + 100 B, of which 5,218 B are the question's own chunk; the rest is shared.
	entry('First-crawl question (on demand)', vpnQuestionLazy, '10899 B'),
	// S-blocklists: the wizard's blocklist step, measured separately so the limit above stays.
	entry('Blocklist wizard step (on demand)', blocklistStepLazy, '8.3 KB')
	// Placeholders for later slices. Fill `path` from the manifest when the chunk exists:
	//   Insights chunk (uPlot) <= 45 KB
];
