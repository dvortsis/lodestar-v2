// The words for how far a start got load only when they're needed. When they can't, what's shown is
// the plain sentence every other failure falls back to, never nothing.
import { render, screen } from '@testing-library/svelte';
import { expect, it, vi } from 'vitest';
import { ApiError } from '$lib/api/client';
import { initLocale } from '$lib/i18n/locale.svelte';
import Failure from './Failure.svelte';
import { installWords } from './logic';

vi.mock('./start', () => {
	throw new Error('gone');
});

it('says the plain sentence when the words for a start cannot be loaded', async () => {
	initLocale('en');
	const failure = { code: 'start_ended', file: null, setting: null };
	render(Failure, { name: 'Prowlarr', failure });
	expect(await screen.findByText(/That didn't work/, {}, { timeout: 10_000 })).toBeTruthy();
	const e = new ApiError(409, 'start_ended', 'raw');
	expect(await installWords(e)).toMatch(/That didn't work/);
});
