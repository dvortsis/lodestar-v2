import { error } from '@sveltejs/kit';

// A topic loads as its own chunk with its text; an unknown name is a 404.
export const load = async ({ params }) => {
	const [{ CHAPTERS }, page] = await Promise.all([
		import('$lib/ui/help/chapters'),
		import('$lib/ui/help/HelpChapter.svelte')
	]);
	if (!Object.hasOwn(CHAPTERS, params.slug)) error(404);
	return { Chapter: page.default, slug: params.slug as keyof typeof CHAPTERS };
};
