// X-field-layout (UI review 2026-11-13, P4): a switch field has no empty label row. The switch
// carries its own label, so it takes the label's place: the switch, its changed-from-default dot
// and the field's options menu sit on one row, at a phone's width and a laptop's. Run on
// /dev/settings-form against the OpenAPI mock, with axe at each width.
import type { Locator } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { expect, test } from './support/test';
import {
	SettingsBackend,
	FIXTURE_INDEX,
	fixtureValues
} from '../src/lib/features/settings/form/testing/e2e-backend';

const PAGE = '/dev/settings-form';

/** The vertical middle of an element, once it has a box. */
async function middle(el: Locator): Promise<{ mid: number; top: number; bottom: number }> {
	const box = await el.boundingBox();
	expect(box, 'the element has a box').not.toBeNull();
	return { mid: box!.y + box!.height / 2, top: box!.y, bottom: box!.y + box!.height };
}

for (const width of [390, 1440]) {
	test(`a switch, its changed dot and the field menu share one row at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		// Paused saved as on: the field differs from its default, so the dot shows.
		const values = fixtureValues();
		values[0]!.fields.paused = { ...values[0]!.fields.paused!, value: true, source: 'db' };
		new SettingsBackend(FIXTURE_INDEX, values).attach(mock);
		await page.setViewportSize({ width, height: 900 });
		await go(PAGE);

		const field = page.locator('[data-field="crawler.paused"]');
		const sw = field.getByRole('switch', { name: 'Pause crawling' });
		await expect(sw).toBeChecked();
		const menu = field.getByRole('button', { name: 'Options for Pause crawling' });
		const dot = field.getByRole('img', { name: 'Changed from default' });
		await expect(menu).toBeVisible();
		await expect(dot).toBeVisible();

		// One control area, holding the switch: no second, empty row under a bare header.
		await expect(field.locator('[data-control]')).toHaveCount(1);
		await expect(field.locator('[data-control]').getByRole('switch')).toHaveCount(1);

		// Each one's middle falls inside the others' boxes: they're on the same line.
		const [s, m, d] = await Promise.all([middle(sw), middle(menu), middle(dot)]);
		for (const [a, b] of [
			[s, m],
			[m, s],
			[d, s],
			[d, m]
		] as const) {
			expect(a.mid).toBeGreaterThanOrEqual(b.top);
			expect(a.mid).toBeLessThanOrEqual(b.bottom);
		}
		// The menu stays at the row's end, after the switch and its dot.
		const [sb, mb, db] = await Promise.all([
			sw.boundingBox(),
			menu.boundingBox(),
			dot.boundingBox()
		]);
		expect(db!.x).toBeGreaterThan(sb!.x);
		expect(mb!.x).toBeGreaterThan(db!.x + db!.width);

		// The switch still reads its help.
		const described = (await sw.getAttribute('aria-describedby')) ?? '';
		expect(described).not.toBe('');
		await expectNoA11yViolations(page);
	});
}
