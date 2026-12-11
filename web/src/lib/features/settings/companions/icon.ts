// Settings → Companions' navigation icon, purpose line and availability check, loaded after the
// navigation shows (the purpose line also when the Settings filter is first used). One module for
// all three keeps the registry entry small (shell/screens.ts).
import { api, ApiError } from '$lib/api/client';
import { m } from '$lib/paraglide/messages.js';
import type { About } from '../shell/screens';

export { default } from '~icons/ph/puzzle-piece-bold';
export const ABOUT: Record<string, About> = {
	companions: { purpose: m.settings_companions_purpose }
};

/** False only when companions are off in this process (`503 companions_unavailable`). */
export const available = (): Promise<boolean> =>
	api.get('/companions').then(
		() => true,
		(e: unknown) => !(e instanceof ApiError && e.code === 'companions_unavailable')
	);
