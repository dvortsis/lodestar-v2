/**
 * The tab's title, "… · Lodestar", for as long as the page is shown. Every page sets one, so none
 * keeps the last page's; a page whose code loads later sets it in its route, as the title is read out
 * when the navigation ends. Not `<svelte:head>`: its helper is about 170 B on
 * each route, and in the runtime that every page loads first if Search used it.
 */
export function pageTitle(title: () => string) {
	$effect(() => {
		document.title = `${title()} · Lodestar`;
	});
}
