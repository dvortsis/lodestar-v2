import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@testing-library/svelte';
import { toast, toasts } from '$lib/ui/feedback/toasts.svelte';
import Missing from './Missing.svelte';
import { missed, missing, part } from './part';
import './words';

afterEach(() => toast.clear());

describe('part', () => {
	it('brings the component, or the line in its place', async () => {
		expect(await part(Promise.resolve({ default: 'a part' }))).toBe('a part');
		expect(await part(Promise.reject(new Error('offline')))).toBe(Missing);
		expect(await missing()).toBe(Missing);
	});
	it('announces the first of several lines, and again once they have gone', () => {
		render(Missing);
		render(Missing);
		expect(screen.getAllByTestId('part-missing').map((p) => p.role)).toEqual(['alert', null]);
		cleanup();
		render(Missing);
		expect(screen.getByRole('alert')).toBeTruthy();
	});
	it('says a missed press once while its message shows', async () => {
		missed();
		missed();
		await missing();
		expect(toasts.items.map((t) => t.kind)).toEqual(['error']);
	});
});
