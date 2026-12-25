/** Sets the tab's title for as long as a part is shown, on a page that may set none of its own: the
 *  result puts `after` back, unless another title has been set since. For an `$effect`. */
export function ownTitle(title: string, after = document.title) {
	document.title = title;
	return () => {
		if (document.title === title) document.title = after;
	};
}
