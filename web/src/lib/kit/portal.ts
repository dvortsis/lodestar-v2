// Moves an element to the frame's place for it (the query field into the top bar, the details panel
// beside the page) and takes it along when its component goes.
export function portal(node: HTMLElement, target: string) {
	document.querySelector(target)?.append(node);
	return { destroy: () => node.remove() };
}
