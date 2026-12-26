import { error } from '@sveltejs/kit';
import { screens } from '$lib/features/settings/shell/screens';

// A name no screen has is a mistyped address: the not-found page, which leads back to Settings.
export const load = ({ params }) => {
	if (!screens.some((s) => s.id === params.section)) error(404);
};
