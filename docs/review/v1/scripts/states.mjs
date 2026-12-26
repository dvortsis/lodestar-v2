// The states the fixture can't reach (plan rows 3, 4, 11, 14 and 15), each answered in the browser with
// made-up data (lib.mjs `answer`), so nothing on the server changes and nothing is downloaded or
// started. Every state names a text it has to show: a capture that doesn't show it is reported as
// "NOT REACHED" and must not be used. Findings from here are marked "simulated".
//
// STATE='^insights' picks states; CELLS as everywhere, default 390 and 1366, light and dark.
// Updates' states need the `updates-on` server as BASE.
import { launch, context, watch, settle, wake, probe, axe, save, shot, answer, stream, emit, box, cells, only, until } from './lib.mjs';
import { HASH } from './routes.mjs';

const SEARCH = '/search?q=lantern';
const index = (over) => (own) => ({ ...own, ...over });
const updates = (over) => (own) => ({ ...own, ...(typeof over === 'function' ? over(own) : over) });

const companion = (over = {}) => ({
	available: null, credentials: ['webui_password'], egress: { from: 'saved', setting: { route: 'direct' } }, failure: null,
	health: 'healthy', held: null, id: 'qbittorrent', installed: '5.0.0', interface: null, licence: 'GPL-2.0-or-later', login: null,
	name: 'qBittorrent', opt_in: false, refusal: null, runs: 'lodestar', sandbox: { level: 'full', reason: 'landlock' },
	sandbox_confirmed: 'full', templates: ['compose'], ...over
});
const prowlarr = { id: 'prowlarr', name: 'Prowlarr', licence: 'GPL-3.0-only', credentials: [], templates: [] };
const none = { installed: null, health: null, egress: null, sandbox: null, sandbox_confirmed: null };
const companions = (...list) => [['/companions', { companions: list }]];

const crawler = (over = {}) => ({
	at: Math.floor(Date.now() / 1000), dht_nodes: 480, fetch_active: 6, fetch_pending: 40, fetched: 120, harvested: 300, paused: false,
	searchable: 1234567, stored: 90, torrents: 1240000, ...over
});
const pill = (state) => async (page) => (await emit(page, 'crawler', crawler({ paused: state === 'paused' }))) && until(page, (want) => document.querySelector('[data-testid="status-pill"]')?.getAttribute('data-state') === want, state);
const busy = (page) => until(page, () => !!document.querySelector('main [aria-busy="true"]'));

/** name: [path, [[api path, answer]…], text it must show, an action first?] */
const STATES = {
	// Row 3: the line above the rows.
	'search-growing': [SEARCH, [['/search/state', index({ growing: true, growth_per_hour: 480 })]], /Index still growing/],
	'search-rebuilding': [SEARCH, [['/search/state', index({ rebuild: { phase: 'building', done: 41200, total: 120000 } })]], /being rebuilt: 41,200 of 120,000/],
	'search-cold': ['/search', [['/search/state', index({ cold_start: true, growing: true, searchable_torrents: 120 })]], /The index is still growing/],
	// Row 4: loading, refining, errors.
	'search-loading': [SEARCH, [['/search', 'hang']], null, busy],
	'search-error': [SEARCH, [['/search', 500]], /Couldn't load torrents/],
	'search-dropped': [SEARCH, [['/search', 'drop']], /Couldn't load torrents|reach Lodestar/],
	'detail-loading': [`/t/${HASH}`, [[`/torrents/${HASH}`, 'hang']], null, busy],
	'detail-error': [`/t/${HASH}`, [[`/torrents/${HASH}`, 500]], /Couldn't load this torrent/],
	// Row 11: Insights.
	'insights-paused': ['/insights', [['/insights/overview', (own) => ({ ...own, kpi: { ...own.kpi, health: { ...own.kpi.health, state: 'paused' } }, stale: { ...own.stale, reason: 'paused', since: own.updated_at } })], ['/crawler', (own) => ({ ...own, paused: true, state: 'paused' })]], /Lodestar is paused/],
	'insights-vpn-down': ['/insights', [['/insights/overview', (own) => ({ ...own, kpi: { ...own.kpi, health: { ...own.kpi.health, state: 'paused' } } })], ['/crawler', (own) => ({ ...own, paused: true, state: 'vpn_down' })]], /VPN down/],
	'insights-error': ['/insights', [['/insights/overview', 500]], /could not load these numbers/],
	'insights-loading': ['/insights', [['/insights/overview', 'hang']], /Loading the latest numbers/],
	'insights-stage-error': ['/insights/fetch', [['/insights/fetch', 500]], /could(n't| not) load|Try again|Retry/],
	// Row 14: Companions, never a real one.
	'companions-none': ['/settings/companions', companions(companion({ ...none, available: '5.0.1', credentials: [] }), companion({ ...prowlarr, ...none, available: '2.0.0' })), /qBittorrent/],
	'companions-healthy': ['/settings/companions', companions(companion({ available: '5.0.1' }), companion({ ...prowlarr, ...none, runs: 'own_container', refusal: 'native_in_container' })), /5\.0\.0/],
	'companions-attention': ['/settings/companions', companions(companion({ health: 'unhealthy', interface: 'cant_follow' }), companion({ ...prowlarr, installed: '2.0.0', health: 'unknown' })), /qBittorrent/],
	// Row 15: Updates, on the `updates-on` server.
	'updates-check-failed': ['/settings/updates', [['/updates', updates((own) => ({ releases: [], status: { ...own.status, state: 'failed', error: 'network' } }))]], /the last check failed/],
	'updates-refused': ['/settings/updates', [['/updates', updates({ notices: ['install_refused_owners'] })]], /Lodestar didn't install the update/],
	'updates-not-saved': ['/settings/updates', [['/updates', updates({ capability: { can_install: false, reason: 'trust_not_saved' } })]], /couldn't save its update trust data/],
	'updates-installing': ['/settings/updates', [], /\(in progress\)/, (page) => emit(page, 'updates', { state: 'installing', version: '0.6.0', bytes_done: null, bytes_total: null, error: null })],
	// The top bar's status, on a page of its own width.
	'pill-crawling': [SEARCH, [], null, pill('crawling')],
	'pill-paused': [SEARCH, [], null, pill('paused')]
};

const pick = process.env.STATE ? new RegExp(process.env.STATE) : only;
const browser = await launch();
let missed = 0;
for (const cell of cells('390:light,390:dark,1366:light,1366:dark'))
	for (const [name, [path, answers, shows, act]] of Object.entries(STATES)) {
		if (!pick.test(name)) continue;
		const ctx = await context(browser, { ...box(cell.width), mode: cell.mode, locale: cell.locale === 'zh' ? 'zh-CN' : undefined });
		if (act && act !== busy) await stream(ctx);
		for (const [api, with_] of answers) await answer(ctx, api, with_);
		const page = await ctx.newPage();
		const log = watch(page);
		await page.goto(path, { waitUntil: 'domcontentloaded' });
		// The app listens from the moment it takes over from the static first paint (#boot).
		await until(page, () => !document.getElementById('boot'));
		await wake(page);
		// The top bar's status loads on the first interaction; a page that keeps loading never settles.
		await page.waitForSelector('[data-testid="status-pill"]', { timeout: 15000 }).catch(() => {});
		// The texts are the English ones; another language is only captured.
		let reached = act ? await act(page) : true;
		if (shows && !cell.locale)
			reached = await until(page, ([source]) => new RegExp(source).test(document.body.innerText.replace(/[\u2019]/g, "'")), [shows.source]);
		if (!answers.some(([, w]) => w === 'hang')) await settle(page);
		const id = `state-${name}@${cell.tag}`;
		const p = await probe(page);
		const a = await axe(page);
		await shot(page, id, false);
		save(id, { cell: id, path, simulated: true, reached, probe: p, axe: a, log: JSON.parse(JSON.stringify(log)) });
		if (!reached) missed++;
		console.log(reached ? 'ok ' : 'NOT REACHED', id, 'hOverflow', p.hOverflow, 'clipped', p.clippedCount, 'axe', a.map((v) => `${v.id}(${v.n})`).join(',') || '-');
		await ctx.close();
	}
await browser.close();
if (missed) process.exitCode = 1;
