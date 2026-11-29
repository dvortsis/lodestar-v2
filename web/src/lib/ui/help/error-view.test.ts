import { render, screen } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';

vi.mock('$app/state', () => import('../../../routes/error.page-state.svelte'));
vi.mock('$app/paths', () => ({ resolve: (r: string) => r }));

import ErrorView from '$lib/shell/ErrorView.svelte';
import { setPage } from '../../../routes/error.page-state.svelte';

describe('error view: Something’s wrong', () => {
	it('links a failure to the "Something’s wrong" topic', () => {
		setPage(500, '/alerts');
		render(ErrorView);
		expect(screen.getByRole('link', { name: "Something's wrong?" }).getAttribute('href')).toBe(
			'/help/problem'
		);
	});

	it('does not on a plain not-found page', () => {
		setPage(404, '/nope');
		render(ErrorView);
		expect(screen.queryByRole('link', { name: "Something's wrong?" })).toBeNull();
	});
});
