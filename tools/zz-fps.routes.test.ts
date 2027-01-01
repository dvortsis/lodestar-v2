// G-v1-ui, point 5: copy to web/e2e/, build, serve on 4173, then RUNS=8 npx playwright test e2e/zz-fps.routes.test.ts --project=core --workers=1 --trace off. Remove it afterwards.
import { body, hits, row, server } from './search-results.fixtures';
import { expect } from '@playwright/test';
import { test } from './support/test';
for (const width of [1366, 390])
	for (let run = 1; run <= Number(process.env.RUNS ?? 5); run++)
		test(`fps ${width} run ${run}`, async ({ page, go, mock }) => {
			await page.setViewportSize({ width, height: width === 390 ? 844 : 768 });
			const all = body(hits(10_000), { total: 10_000 });
			server(mock, () => all);
			await go('/search?q=lantern');
			await expect(row(page, 1)).toBeVisible();
			await page.waitForLoadState('networkidle');
			const r = await page.evaluate(
				(ms) =>
					new Promise<{ gaps: number[]; y: number; h: number }>((done) => {
						const t: number[] = [];
						const step = (now: number) => {
							t.push(now);
							window.scrollBy(0, 60);
							if (now - t[0] < ms) requestAnimationFrame(step);
							else done({ gaps: t.slice(1).map((v, i) => v - t[i]), y: scrollY, h: document.documentElement.scrollHeight });
						};
						requestAnimationFrame(step);
					}),
				6000
			);
			const total = r.gaps.reduce((a, b) => a + b, 0);
			const s = [...r.gaps].sort((a, b) => a - b);
			console.log(
				`FPS ${width} ${((r.gaps.length * 1000) / total).toFixed(2)} late ${r.gaps.filter((g) => g > 25).length}/${r.gaps.length} p99 ${s[Math.floor(s.length * 0.99)].toFixed(1)} max ${s.at(-1)!.toFixed(1)} y ${Math.round(r.y)}/${r.h}`
			);
			expect(r.y).toBeGreaterThan(10_000);
		});
