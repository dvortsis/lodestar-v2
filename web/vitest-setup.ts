import { afterEach } from 'vitest';
import { cleanup, configure } from '@testing-library/svelte';

// `findBy…` and `waitFor` give up after 1 s by default, which a busy CI machine passes when a
// screen's first render loads its code. The repo's waits are at least 10 s (CLAUDE.md); a wait
// still ends as soon as its condition holds.
configure({ asyncUtilTimeout: 10_000 });

afterEach(() => cleanup());
