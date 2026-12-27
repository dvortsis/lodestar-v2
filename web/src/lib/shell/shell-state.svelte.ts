// Shell UI state: the command palette, the rail and the details panel beside the page.
const RAIL_KEY = 'lodestar.rail';
const wide = matchMedia('(min-width: 1200px)');
const phone = matchMedia('(max-width: 767px)');

let paletteOpen = $state(false);
let stored: string | null = null;
try {
	stored = localStorage.getItem(RAIL_KEY);
} catch {
	// storage blocked: the rail follows the window
}
/** The person's choice, else what the window has room for. */
let choice = $state(stored);
let roomy = $state(wide.matches);
let narrow = $state(phone.matches);
let drawer = $state(false);
wide.addEventListener('change', (e) => (roomy = e.matches));
phone.addEventListener('change', (e) => ((narrow = e.matches), (drawer = false)));

/** The details panel: beside the page, over it, or not there; and its width in px, when dragged. */
let panel = $state<{ mode: 'beside' | 'over'; width?: number } | null>(null);

export const shell = {
	get paletteOpen() {
		return paletteOpen;
	},
	set paletteOpen(v: boolean) {
		paletteOpen = v;
	},
	togglePalette() {
		paletteOpen = !paletteOpen;
	},
	get railCollapsed() {
		return !narrow && (choice ? choice === 'collapsed' : !roomy);
	},
	get railOpen() {
		return drawer;
	},
	set railOpen(v: boolean) {
		drawer = v;
	},
	/** On a phone the rail is a drawer; elsewhere it folds to its icons, and stays as chosen. */
	toggleRail() {
		if (narrow) return void (drawer = !drawer);
		choice = shell.railCollapsed ? 'open' : 'collapsed';
		try {
			localStorage.setItem(RAIL_KEY, choice);
		} catch {
			// storage blocked: for this visit
		}
	},
	get panel() {
		return panel;
	},
	set panel(v) {
		panel = v;
	}
};
