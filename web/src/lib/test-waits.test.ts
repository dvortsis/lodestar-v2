import { getConfig } from '@testing-library/svelte';
import { expect, it } from 'vitest';

it('waits at least 10 s for something to appear (CLAUDE.md, vitest-setup.ts)', () => {
	expect(getConfig().asyncUtilTimeout).toBeGreaterThanOrEqual(10_000);
});
