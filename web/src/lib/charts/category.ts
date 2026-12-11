// Category colours for keys that aren't file groups: Insights' segment bars (I20). Kept apart from
// shared.ts, which nearly every route loads through CategoryBar, so only Insights carries the map.
import { GROUP_COLOR, GROUP_ORDER, type Group } from './shared';

/**
 * A content type's category group, as the server groups them for Insights' segments
 * (crates/api/src/insights.rs `group_of`). Adult has no colour group.
 */
const TYPE_GROUP: Record<string, Group> = {
	movie: 'video',
	tv: 'video',
	video: 'video',
	music: 'audio',
	audiobook: 'audio',
	ebook: 'documents',
	comic: 'documents',
	software: 'software',
	game: 'software',
	images: 'images',
	other: 'other'
};

/**
 * The data colour for a category group or a content type ("video", "movie"): the same slot as in
 * rows and the composition bar (design-tokens.md §3). Anything outside the groups (adult,
 * unclassified, an unknown key) takes the neutral `--data-other`.
 */
export function categoryColor(key: string): string {
	const group = (GROUP_ORDER as readonly string[]).includes(key)
		? (key as Group)
		: Object.hasOwn(TYPE_GROUP, key)
			? TYPE_GROUP[key]!
			: 'other';
	return GROUP_COLOR[group];
}
