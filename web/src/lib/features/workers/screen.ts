// Settings → Workers (WK-16, §19.7). The icon, the purpose line and the body load on their own
// (icon.ts, which also holds the purpose line, and body.ts), so every Settings page carries only
// this entry and its title.
import { m } from '$lib/paraglide/messages.js';
import type { Screen } from '../settings/shell/screens';

export const screen: Screen = {
	id: 'workers',
	group: 'crawling',
	title: () => m.workers_title(),
	about: () => import('./icon').then((a) => a.ABOUT),
	iconLoad: () => import('./icon'),
	load: () => import('./body').then((b) => b.load())
};

export default screen;
