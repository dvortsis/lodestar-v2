// The skin and the text size (UI-look). Per browser for now: the account's preferences have no field
// for them yet. The pre-paint script (scripts/themes.ts) reads the same keys before the first drawing.
export const SKINS = [
	'modern',
	'retro-90s',
	'minimalistic',
	'retro-futuristic',
	'futuristic'
] as const;
export type Skin = (typeof SKINS)[number];
export const SCALES = [90, 100, 112, 125] as const;
export const SKIN_KEY = 'lodestar.skin';
export const SCALE_KEY = 'lodestar.scale';

const root = () => document.documentElement;
let skin = $state<Skin>(SKINS.find((s) => s === root().dataset.skin) ?? 'modern');
let scale = $state(Number(root().style.getPropertyValue('--font-scale')) * 100 || 100);

const keep = (key: string, value: string) => {
	try {
		localStorage.setItem(key, value);
	} catch {
		/* storage blocked: the choice lasts for this visit */
	}
};

export const look = {
	get skin() {
		return skin;
	},
	get scale() {
		return Math.round(scale);
	},
	/** Loads the skin's sheet first, so the page never stands between two skins. */
	async setSkin(next: Skin) {
		const id = 'skin-sheet';
		const old = document.getElementById(id);
		if (next !== 'modern') {
			const link = document.createElement('link');
			link.rel = 'stylesheet';
			link.href = `/skins/${next}.css`;
			await new Promise((done, failed) => {
				link.onload = done;
				link.onerror = failed;
				document.head.append(link);
			});
			link.id = id;
		}
		root().dataset.skin = skin = next;
		old?.remove();
		keep(SKIN_KEY, next);
	},
	setScale(next: number) {
		scale = next;
		root().style.setProperty('--font-scale', String(next / 100));
		keep(SCALE_KEY, String(next));
	}
};
