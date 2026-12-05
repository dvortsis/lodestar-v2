// Copy of docs/review/2026-11-13-ui-ux/scripts/flow-touch-targets.mjs for M8-DR-a (docs/review/v1/early).
// Changes: condition waits (lib.mjs settle) instead of fixed sleeps; torrent hashes read from fixture.json.
if (!process.env.FIXDIR) throw new Error('set FIXDIR to the fixture folder (see the README)');
import { launch, context, settle, wake } from './lib.mjs';
import { readFileSync as __rf } from 'node:fs';
const __man = JSON.parse(__rf(process.env.FIXDIR + '/fixture.json', 'utf8'));
const [H1, H2] = __man.torrents.filter((t) => t.name.includes('Lantern')).map((t) => t.hash);
const browser = await launch();
const ctx = await context(browser, { width: 390, height: 800, coarse: true });
const page = await ctx.newPage();
for (const p of ['/search?q=lantern', '/insights', '/settings/filters', '/alerts', '/settings/security', '/logs', '/discover', '/settings/sources', '/settings/about', `/compare?h=${H1}`]) {
  await page.goto(p); await settle(page); await wake(page); await settle(page);
  const r = await page.evaluate(() => {
    const out = {}; let n = 0;
    for (const el of document.querySelectorAll('a[href],button,input:not([type=hidden]),select,summary,[role=button],[role=checkbox],[role=switch],[role=tab],[role=radio]')) {
      const r = el.getBoundingClientRect(); if (r.width < 2 || r.height < 2) continue; const cs = getComputedStyle(el); if (cs.visibility === 'hidden') continue;
      if (el.tagName === 'A' && cs.display === 'inline') continue; n++;
      // a label wrapping an input extends its target
      const lab = el.closest('label'); const rr = lab ? lab.getBoundingClientRect() : r;
      if (rr.width < 44 || rr.height < 44) { const k = `${el.tagName.toLowerCase()}${el.getAttribute('role') ? '[' + el.getAttribute('role') + ']' : ''}.${(el.className || '').toString().split(/\s+/)[0]} ${Math.round(rr.width)}x${Math.round(rr.height)} "${(el.getAttribute('aria-label') || el.textContent || el.type || '').trim().slice(0, 18)}"`; out[k] = (out[k] || 0) + 1; }
    }
    return { n, under: Object.entries(out).sort((a, b) => b[1] - a[1]).slice(0, 9), total: Object.values(out).reduce((a, b) => a + b, 0) };
  });
  console.log(p, 'interactive', r.n, 'under44', r.total, JSON.stringify(r.under));
}
await browser.close();
