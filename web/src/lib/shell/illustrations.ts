/** Whether illustrations are off: the account's choice, or the browser's data saver. Read from the
 *  per-browser cache (written by `applyLook` on every change): the pre-paint script sets the theme
 *  only and the appearance boot waits for the first interaction, so the cache is what a first view
 *  has. */
export function illustrationsOff(): boolean {
	try {
		return !!(
			(navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData ||
			!JSON.parse(localStorage['lodestar.appearance']).illustrations
		);
	} catch {
		return false; // no cache yet, or storage blocked: show them
	}
}
