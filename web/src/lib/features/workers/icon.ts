// Settings → Workers' navigation icon and purpose line, loaded after the navigation shows (the
// purpose line also when the Settings filter is first used). One module for both keeps the
// registry entry small (settings/shell/screens.ts).
import { m } from '$lib/paraglide/messages.js';
import type { About } from '../settings/shell/screens';

export { default } from '~icons/ph/computer-tower-bold';
/** The purpose line, which the screen shows under its heading too. */
export const PURPOSE = m.workers_purpose;
export const ABOUT: Record<string, About> = { workers: { purpose: PURPOSE } };
