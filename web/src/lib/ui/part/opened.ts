// For a dialog or drawer that a press opens and that loads on demand (part.ts for the rest).
import { missed } from './part';

/**
 * What `load` brings. If it can't load, a message says so and `undo` takes back what the press set,
 * so the next press asks again; this never settles then, so there is nothing to render.
 */
export const opened = <T>(load: Promise<{ default: T }>, undo: () => void): Promise<T> =>
	load.then(
		(mod) => mod.default,
		() => {
			missed();
			undo();
			return new Promise<never>(() => {});
		}
	);
