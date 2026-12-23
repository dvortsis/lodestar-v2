import { afterEach, vi } from 'vitest';
import { cleanup, configure } from '@testing-library/svelte';

// Waits give up after 1 s by default, which a busy CI machine passes when a screen's first render
// loads its code. The repo's waits are at least 10 s (CLAUDE.md); a wait still ends as soon as its
// condition holds. scripts/short-waits.mjs keeps a single call from setting less.
const WAIT_MS = 10_000;

// `findBy…` and Testing Library's `waitFor`. (`expect.poll` has a setting: vite.config.ts.)
configure({ asyncUtilTimeout: WAIT_MS });

// Vitest has no setting for `vi.waitFor` and `vi.waitUntil`. A number is the call's own limit.
const patient = <O extends { timeout?: number }>(options?: number | O) =>
	typeof options === 'number' ? options : { ...options, timeout: options?.timeout ?? WAIT_MS };
const { waitFor, waitUntil } = vi;
vi.waitFor = (callback, options) => waitFor(callback, patient(options));
vi.waitUntil = (callback, options) => waitUntil(callback, patient(options));

afterEach(() => cleanup());
