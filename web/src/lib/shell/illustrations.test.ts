import { afterEach, describe, expect, it, vi } from 'vitest';
import { illustrationsOff } from './illustrations';

afterEach(() => {
	localStorage.clear();
	vi.unstubAllGlobals();
});
const save = (value: string) => localStorage.setItem('lodestar.appearance', value);

describe('illustrationsOff', () => {
	it('shows them until something says otherwise', () => {
		expect(illustrationsOff()).toBe(false);
		save('not json');
		expect(illustrationsOff()).toBe(false);
	});

	it('follows the account’s choice, as last cached', () => {
		save(JSON.stringify({ illustrations: false }));
		expect(illustrationsOff()).toBe(true);
		save(JSON.stringify({ illustrations: true }));
		expect(illustrationsOff()).toBe(false);
	});

	it('is off while the browser saves data, whatever the choice', () => {
		save(JSON.stringify({ illustrations: true }));
		vi.stubGlobal('navigator', { connection: { saveData: true } });
		expect(illustrationsOff()).toBe(true);
	});
});
