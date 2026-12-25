import { error } from '@sveltejs/kit';

const STAGES = ['discover', 'fetch', 'understand', 'index', 'serve'] as const;

// Any other name is a mistyped address: the not-found page, which leads back to Insights.
export const load = ({ params }) => {
	const stage = STAGES.find((s) => s === params.stage);
	if (!stage) error(404);
	return { stage };
};
