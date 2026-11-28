import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRawSnippet } from 'svelte';
import { fireEvent, render, screen } from '@testing-library/svelte';
import ResultRow from './ResultRow.svelte';
import type { SearchHit } from './ResultRow.svelte';
import { ROW_FILTER } from './badges';
import { hit } from './fixtures';

const actions = createRawSnippet<[SearchHit]>(() => ({ render: () => '<span></span>' }));

describe('ResultRow: click a badge to filter (§4c)', () => {
	let opened = vi.fn();
	const sent = vi.fn();
	const on = (e: Event) => sent((e as CustomEvent).detail);
	beforeEach(() => {
		opened = vi.fn();
		window.addEventListener(ROW_FILTER, on);
		document.body.addEventListener('click', opened);
	});
	afterEach(() => {
		window.removeEventListener(ROW_FILTER, on);
		document.body.removeEventListener('click', opened);
		sent.mockClear();
	});

	it('sends the facet and value, and does not open the row', async () => {
		render(ResultRow, {
			hit: hit(1, { content_type: 'movie', resolution: '1080p' }),
			density: 'comfortable',
			testid: 'r',
			actions
		});
		await fireEvent.click(screen.getByTestId('r-badge-res'));
		expect(sent).toHaveBeenCalledWith({ facet: 'res', value: '1080p' });
		expect(opened).not.toHaveBeenCalled();
	});
});
