// Copy of docs/review/v1/early/scripts/lib.mjs for M8-DR (docs/review/v1).
// Changes: forced colours and print, `answer()` for the states the fixture can't reach, and the
// width and cell lists every script shares.
// Shared helpers for the UI review harness. Playwright and axe resolve from web/node_modules.
import { createRequire } from 'node:module';
import { mkdirSync, writeFileSync, readFileSync } from 'node:fs';
const require = createRequire(new URL('../../../../web/', import.meta.url));
export const { chromium } = require('playwright');
export const AxeBuilder = require('@axe-core/playwright').default;

const need = (k) => {
	if (!process.env[k]) throw new Error(`set ${k} (see the README); the scripts have no built-in server, folder or output`);
	return process.env[k];
};
export const BASE = need('BASE');
export const PASSWORD = process.env.PASSWORD ?? 'correct horse battery';
export const OUT = need('OUT');
/** The fixture folder (its fixture.json names the torrents). */
export const FIXDIR = () => need('FIXDIR');
mkdirSync(OUT, { recursive: true });

export const WIDTHS = [320, 390, 768, 1024, 1366, 1440, 1920, 2560];
/** The page's box at a width: below 700 px a phone, with touch. */
export const box = (width) => ({ width, height: width < 700 ? 800 : 900, coarse: width < 700 });
/** `CELLS='390:light,1366:dark'`, else the script's own. */
export const cells = (own) =>
	(process.env.CELLS ?? own).split(',').map((c) => {
		const [width, mode, locale] = c.split(':');
		return { width: +width, mode, locale, tag: [width, mode, locale].filter(Boolean).join('-') };
	});
export const only = process.env.ONLY ? new RegExp(process.env.ONLY) : /./;

export async function launch() {
	return chromium.launch({ executablePath: need('PW_CHROMIUM_PATH'), args: ['--no-sandbox'] });
}

/** Where the page keeps its own value for the session (web/src/lib/api/client.ts). */
const PAGE_KEY = 'lodestar.page';

let session;
/**
 * Signs in once. Returns a `storageState` for `browser.newContext`: the cookie and, from a server
 * that gives one, the page's own value. As a starting state, not an init script, a script that signs
 * out or in again keeps what the page stored since.
 */
export async function signIn(browser) {
	if (session) return session;
	const ctx = await browser.newContext({ baseURL: BASE });
	const res = await ctx.request.post('/api/v1/login', { data: { password: PASSWORD } });
	if (!res.ok()) throw new Error('login failed ' + res.status() + ' ' + (await res.text()));
	const { page_value: value } = await res.json();
	const { cookies } = await ctx.storageState();
	const origins = value ? [{ origin: new URL(BASE).origin, localStorage: [{ name: PAGE_KEY, value }] }] : [];
	await ctx.close();
	return (session = { cookies, origins });
}

const THEMES = JSON.parse(readFileSync(new URL('../../../../web/static/themes.json', import.meta.url), 'utf8'));
/** The cache entry the pre-paint script reads for a theme id; Riverstone (built in) needs none. */
export function themeEntry(id) {
	if (!id || id.startsWith('riverstone-')) return undefined;
	const t = THEMES.themes.find((x) => x.id === id);
	if (!t) throw new Error('unknown theme ' + id);
	return { id, vars: Object.fromEntries(THEMES.keys.map((k, i) => [k, t.values[i]])) };
}
export const FAMILIES = [...new Set(THEMES.themes.map((t) => t.id.replace(/-(light|dark)$/, '')))];

export async function context(browser, { width, height = 900, mode = 'light', coarse = false, signedIn = true, reducedMotion, forcedColors, locale, theme, scale = 1 } = {}) {
	const ctx = await browser.newContext({
		baseURL: BASE,
		storageState: signedIn ? await signIn(browser) : undefined,
		viewport: { width, height },
		deviceScaleFactor: scale,
		hasTouch: coarse,
		isMobile: coarse,
		colorScheme: mode,
		reducedMotion: reducedMotion ?? 'no-preference',
		forcedColors: forcedColors ?? 'none',
		locale: locale ?? 'en-US'
	});
	// Count API requests from a page's first load, so settle() sees them too.
	ctx.on('page', (page) => track(page));
	// `theme` is a theme id such as 'nord-dark'; its mode wins over `mode`.
	const stored = { mode };
	const e = themeEntry(theme);
	if (e) {
		stored.mode = theme.endsWith('-dark') ? 'dark' : 'light';
		stored[stored.mode] = e;
	}
	// Signed in, the server's preferences choose the family, so a theme cell answers that one read
	// as if the user had picked the theme in Appearance. Nothing on the server changes.
	if (e) {
		const family = theme.replace(/-(light|dark)$/, '');
		await ctx.route('**/api/v1/settings/preferences', async (route) => {
			if (route.request().method() !== 'GET') return route.continue();
			const res = await route.fetch();
			let body = await res.text();
			try {
				const j = JSON.parse(body);
				if (j?.fields?.theme) j.fields.theme.value = family;
				if (j?.fields?.theme_dark) j.fields.theme_dark.value = '';
				if (j?.fields?.mode) j.fields.mode.value = stored.mode;
				body = JSON.stringify(j);
			} catch {}
			await route.fulfill({ response: res, body });
		});
	}
	await ctx.addInitScript((s) => {
		try {
			localStorage.setItem('lodestar.theme', JSON.stringify(s));
		} catch {}
	}, stored);
	return ctx;
}

export function watch(page) {
	const log = { console: [], pageErrors: [], failed: [], http: [] };
	page.on('console', (m) => {
		if (m.type() === 'error' || m.type() === 'warning') log.console.push(`${m.type()}: ${m.text()}`.slice(0, 400));
	});
	page.on('pageerror', (e) => log.pageErrors.push(String(e).slice(0, 400)));
	page.on('requestfailed', (r) => log.failed.push(`${r.method()} ${r.url()} ${r.failure()?.errorText}`));
	page.on('response', (r) => {
		if (r.status() >= 400) log.http.push(`${r.status()} ${r.request().method()} ${r.url().replace(BASE, '')}`);
	});
	return log;
}

// API requests in flight per page, not counting the live event stream, which stays open.
const inflight = new WeakMap();
export function track(page) {
	if (inflight.has(page)) return inflight.get(page);
	const set = new Set();
	const api = (r) => /\/api\//.test(r.url()) && !/\/api\/v1\/events/.test(r.url());
	page.on('request', (r) => api(r) && set.add(r));
	page.on('requestfinished', (r) => set.delete(r));
	page.on('requestfailed', (r) => set.delete(r));
	// The app may leave a refusal's body unread, and Chromium then never calls it finished.
	page.on('response', (r) => r.status() >= 400 && set.delete(r.request()));
	inflight.set(page, set);
	return set;
}

/**
 * Waits until the page is quiet: no API request in flight (the live event stream aside), fonts
 * loaded, and no DOM change for `quietMs` (plus network idle with NETIDLE=1). Every wait is a
 * condition with a deadline (`deadline`, default 10 s); none assumes work is done. A page that never
 * settles is logged, and the result says which condition failed.
 */
export async function settle(page, quietMs = 300, deadline = 10000) {
	const set = track(page);
	const seen = { network: true, api: true, quiet: true };
	// The app keeps a live connection open, so network idle rarely comes; it is only waited for with
	// NETIDLE=1.
	if (process.env.NETIDLE === '1') {
		try {
			await page.waitForLoadState('networkidle', { timeout: deadline });
		} catch {
			seen.network = false;
		}
	}
	const end = Date.now() + deadline;
	try {
		for (;;) {
			await page.waitForFunction(
				({ quietMs }) => {
					const w = window;
					if (!w.__lsQuiet) {
						w.__lsQuiet = { last: performance.now() };
						new MutationObserver(() => (w.__lsQuiet.last = performance.now())).observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
					}
					return document.fonts.status === 'loaded' && performance.now() - w.__lsQuiet.last >= quietMs;
				},
				{ quietMs },
				{ timeout: Math.max(1, end - Date.now()), polling: 100 }
			);
			if (set.size === 0) break;
			if (Date.now() >= end) {
				seen.api = false;
				break;
			}
			const timeout = Math.max(1, end - Date.now());
			await Promise.race(['requestfinished', 'response'].map((e) => page.waitForEvent(e, { timeout }).catch(() => {})));
		}
	} catch {
		seen.quiet = false;
	}
	seen.ok = seen.network && seen.api && seen.quiet;
	if (!seen.ok) console.log(`  NOT SETTLED ${page.url()} ${JSON.stringify(seen)}`);
	return seen;
}

/** Waits for `fn` (run in the page) to be truthy, deadline >= 10 s; returns false on timeout. */
export async function until(page, fn, arg, deadline = 10000) {
	try {
		await page.waitForFunction(fn, arg, { timeout: Math.max(deadline, 10000), polling: 100 });
		return true;
	} catch {
		return false;
	}
}

// Wake the lazy chrome (it loads on the first interaction).
export async function wake(page) {
	await page.mouse.move(5, 5);
	await page.dispatchEvent('body', 'pointerdown').catch(() => {});
	await settle(page);
}

export async function probe(page) {
	return page.evaluate(() => {
		const vw = window.innerWidth;
		const de = document.documentElement;
		const sel = (el) => {
			const parts = [];
			let e = el;
			for (let i = 0; e && e !== document.body && i < 4; i++, e = e.parentElement) {
				let s = e.tagName.toLowerCase();
				if (e.id) s += '#' + e.id;
				const t = e.getAttribute('data-testid');
				if (t) s += `[testid=${t}]`;
				else if (typeof e.className === 'string' && e.className) s += '.' + e.className.split(/\s+/).slice(0, 2).join('.');
				parts.unshift(s);
			}
			return parts.join(' > ').slice(0, 200);
		};
		const visible = (el) => {
			const r = el.getBoundingClientRect();
			if (r.width < 1 || r.height < 1) return false;
			const cs = getComputedStyle(el);
			if (cs.visibility === 'hidden' || cs.display === 'none' || +cs.opacity === 0) return false;
			// sr-only
			if (cs.position === 'absolute' && r.width <= 1 && r.height <= 1) return false;
			if (cs.clipPath && cs.clipPath !== 'none' && r.width <= 2) return false;
			return true;
		};
		const scrollParentX = (el) => {
			for (let e = el.parentElement; e; e = e.parentElement) {
				const cs = getComputedStyle(e);
				if (/(auto|scroll|hidden|clip)/.test(cs.overflowX) && e !== document.body && e !== de) return e;
			}
			return null;
		};
		const out = {};
		out.url = location.pathname + location.search;
		out.title = document.title;
		out.hOverflow = de.scrollWidth - vw;
		out.bodyH = de.scrollHeight;
		// Elements that stick out of the viewport and are not inside a clipped/scrolling box.
		const poke = [];
		for (const el of document.querySelectorAll('body *')) {
			if (!visible(el)) continue;
			const r = el.getBoundingClientRect();
			if (r.right > vw + 1 || r.left < -1) {
				if (scrollParentX(el)) continue;
				const cs = getComputedStyle(el);
				if (cs.position === 'fixed' && (r.left >= vw || r.right <= 0)) continue;
				poke.push(`${sel(el)} [${Math.round(r.left)}..${Math.round(r.right)}]`);
				if (poke.length >= 8) break;
			}
		}
		out.poke = poke;
		// Interactive targets.
		const inter = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=switch],[role=tab],[role=menuitem],[role=option],[role=radio]';
		const small = [];
		const unnamed = [];
		let nInter = 0;
		for (const el of document.querySelectorAll(inter)) {
			if (!visible(el)) continue;
			nInter++;
			const r = el.getBoundingClientRect();
			// inline links inside text are exempt from target size
			const inlineLink = el.tagName === 'A' && getComputedStyle(el).display === 'inline';
			if (!inlineLink && (r.width < 24 || r.height < 24)) small.push(`${sel(el)} ${Math.round(r.width)}x${Math.round(r.height)}`);
			const name = (el.getAttribute('aria-label') || el.getAttribute('aria-labelledby') || el.textContent || el.getAttribute('title') || el.getAttribute('placeholder') || (el.labels && el.labels.length ? 'l' : '') || el.getAttribute('value') || '').trim();
			if (!name && !el.querySelector('img[alt]')) unnamed.push(sel(el));
		}
		out.nInteractive = nInter;
		out.small = small.slice(0, 25);
		out.smallCount = small.length;
		out.unnamed = unnamed.slice(0, 10);
		// Text sizes and clipped text.
		const sizes = {};
		const tiny = [];
		const clipped = [];
		const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
		const seen = new Set();
		while (walker.nextNode()) {
			const n = walker.currentNode;
			if (!n.nodeValue.trim()) continue;
			const el = n.parentElement;
			if (!el || seen.has(el) || !visible(el)) continue;
			seen.add(el);
			const cs = getComputedStyle(el);
			const fs = parseFloat(cs.fontSize);
			const key = `${fs}/${cs.lineHeight}/${cs.fontWeight}`;
			sizes[key] = (sizes[key] || 0) + 1;
			if (fs < 12) tiny.push(`${sel(el)} ${fs}px "${n.nodeValue.trim().slice(0, 30)}"`);
			// clipped: nearest block with overflow hidden where scrollWidth > clientWidth
			for (let e = el, i = 0; e && i < 3; e = e.parentElement, i++) {
				const c = getComputedStyle(e);
				if ((c.overflowX === 'hidden' || c.overflowX === 'clip') && e.scrollWidth > e.clientWidth + 1 && e.clientWidth > 0) {
					const hasTitle = e.getAttribute('title') || el.getAttribute('title');
					clipped.push(`${sel(e)} "${(e.textContent || '').trim().slice(0, 50)}" ${hasTitle ? '(title)' : ''} ${c.textOverflow}`);
					break;
				}
			}
		}
		out.typeScale = sizes;
		out.tiny = tiny.slice(0, 10);
		out.clipped = [...new Set(clipped)].slice(0, 15);
		out.clippedCount = clipped.length;
		// Headings.
		out.headings = [...document.querySelectorAll('h1,h2,h3,h4,h5,h6')].filter(visible).map((h) => `${h.tagName}:${(h.textContent || '').trim().slice(0, 50)}`).slice(0, 40);
		out.landmarks = [...document.querySelectorAll('header,nav,main,aside,footer,[role=search],[role=region],[role=complementary],section[aria-label],section[aria-labelledby],form[aria-label]')].filter(visible).map((l) => `${l.tagName.toLowerCase()}${l.getAttribute('role') ? '[' + l.getAttribute('role') + ']' : ''}:${l.getAttribute('aria-label') || l.getAttribute('aria-labelledby') || ''}`).slice(0, 30);
		// Images.
		out.imgNoAlt = [...document.querySelectorAll('img')].filter((i) => !i.hasAttribute('alt')).map(sel);
		out.imgNoDims = [...document.querySelectorAll('img')].filter((i) => !i.getAttribute('width') || !i.getAttribute('height')).map(sel);
		// Radii in use (for the geometry check).
		const radii = {};
		for (const el of document.querySelectorAll('body *')) {
			if (!visible(el)) continue;
			const cs = getComputedStyle(el);
			const r = cs.borderTopLeftRadius;
			if (r && r !== '0px') {
				const hasBox = cs.backgroundColor !== 'rgba(0, 0, 0, 0)' || cs.borderTopWidth !== '0px';
				if (hasBox) radii[r] = (radii[r] || 0) + 1;
			}
		}
		out.radii = radii;
		out.lang = de.lang;
		out.theme = de.getAttribute('data-theme');
		return out;
	});
}

export async function axe(page, opts = {}) {
	let b = new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa', 'best-practice']);
	if (opts.include) b = b.include(opts.include);
	const res = await b.analyze();
	return res.violations.map((v) => ({
		id: v.id,
		impact: v.impact,
		help: v.help,
		n: v.nodes.length,
		targets: v.nodes.slice(0, 4).map((n) => `${n.target.join(' ')} :: ${(n.failureSummary || '').split('\n').slice(1, 2).join(' ').trim().slice(0, 160)}`)
	}));
}

export function save(name, data) {
	writeFileSync(`${OUT}/${name}.json`, JSON.stringify(data, null, 1));
}

export async function shot(page, name, full = true) {
	await page.screenshot({ path: `${OUT}/${name}.png`, fullPage: full, animations: 'disabled' });
}

/**
 * Answers one API read in the browser, for a state the fixture can't reach. `path` is the part after
 * `/api/v1`, `with_` a status, a body, 'hang' (never answers) or 'drop' (the connection fails), or a
 * function of the server's own answer that returns the body. Nothing on the server changes. Findings
 * made this way are marked "simulated".
 */
export async function answer(ctx, path, with_) {
	await ctx.route(
		(url) => url.pathname === '/api/v1' + path,
		async (route) => {
			if (route.request().method() !== 'GET' && route.request().method() !== 'POST') return route.fallback();
			if (with_ === 'hang') return; // stays pending until the page closes
			if (with_ === 'drop') return route.abort('connectionrefused');
			if (typeof with_ === 'number')
				return route.fulfill({ status: with_, contentType: 'application/json', body: JSON.stringify({ error: { code: 'internal', message: 'Simulated failure.' } }) });
			if (typeof with_ !== 'function') return route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(with_) });
			const res = await route.fetch();
			const text = await res.text();
			let own = null;
			try {
				own = JSON.parse(text);
			} catch {}
			await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify(await with_(own)) });
		}
	);
}

/**
 * Replaces the live event stream with one the script writes: `emit(page, 'crawler', {…})` sends an
 * event; in the page, `__drStream.lose()` and `.back()` stop and start it as a server would. Call it
 * before the page opens.
 */
export async function stream(ctx) {
	await ctx.addInitScript(() => {
		const real = window.fetch.bind(window);
		const open = [];
		let id = 0;
		let gone = false;
		window.__drStream = {
			count: () => open.length,
			emit: (topic, data) => {
				const frame = new TextEncoder().encode(`id: ${++id}\nevent: ${topic}\ndata: ${JSON.stringify(data)}\n\n`);
				for (const c of open) c.enqueue(frame);
			},
			/** The server stops: the connection ends and no new one opens until `back()`. */
			lose: () => {
				gone = true;
				for (const c of open.splice(0)) c.close();
			},
			back: () => (gone = false)
		};
		window.fetch = (input, init) => {
			const url = new URL(typeof input === 'string' ? input : (input.url ?? String(input)), location.href);
			if (url.pathname !== '/api/v1/events') return real(input, init);
			if (gone) return Promise.reject(new TypeError('Failed to fetch'));
			let mine;
			const body = new ReadableStream({
				start(c) {
					mine = c;
					open.push(c);
				},
				cancel() {
					open.splice(open.indexOf(mine), 1);
				}
			});
			return Promise.resolve(new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } }));
		};
	});
}
const connected = (page) => until(page, () => window.__drStream.count() > 0, undefined, 40000);
export async function emit(page, topic, data) {
	if (!(await connected(page))) return false;
	await page.evaluate(([t, d]) => window.__drStream.emit(t, d), [topic, data]);
	return true;
}
