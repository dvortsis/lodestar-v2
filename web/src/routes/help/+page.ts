// The help landing is its own chunk, outside the Search budget (§10.1, §10.14.1).
export const load = async () => ({
	Help: (await import('$lib/ui/help/HelpIndex.svelte')).default
});
