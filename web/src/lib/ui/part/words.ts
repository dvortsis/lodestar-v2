// What stands in for a part that couldn't load. The shell fetches this right after it mounts
// (shell/later.ts), so it's here when the network isn't; loading it hands it to part.ts.
import { m } from '$lib/paraglide/messages.js';
import { toast, toasts } from '$lib/ui/feedback/toasts.svelte';
import Missing from './Missing.svelte';
import { hand } from './part';

hand({
	Missing,
	say() {
		const text = m.search_query_part_failed();
		if (!toasts.items.some((t) => t.text === text)) toast.push({ kind: 'error', text });
	}
});
