// One hop to the body: its preload list is fetched when Workers opens, not with every Settings page.
export const load = () => import('./WorkersScreen.svelte');
