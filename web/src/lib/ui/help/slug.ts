// The help topics' names (§10.14.1), a type only, so nothing ships to a screen that names one.
// A screen's Help link is a plain anchor, `<a class="link ls-focus target w-fit text-small"
// href="{resolve('/help')}/<slug>">` with its own message key per screen (`help_link_<screen>`; a key shared by routes is a chunk each carries alone): not a component (about 0.75 kB gzipped
// in every route that uses it) and not a shared class string, which would be a chunk of its own on
// the Search route's first load.

export type HelpSlug =
	| 'getting-started'
	| 'search'
	| 'torrent'
	| 'discover'
	| 'insights'
	| 'alerts'
	| 'compare'
	| 'logs'
	| 'settings'
	| 'safety'
	| 'connect'
	| 'companions'
	| 'problem';
