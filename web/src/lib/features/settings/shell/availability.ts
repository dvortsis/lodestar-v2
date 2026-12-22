// Screens that can't act in this run (§10.10.2, DR-a-22): the `/system` read and the rule. The
// Settings shell (through find-keys.ts, once the navigation shows) and the command palette's
// "Settings: …" rows ask; screens.ts holds the answer that find reads. Record:
// docs/decisions/2026-12-19-X-dra-companions-nav.md.
import { api } from '$lib/api/client';
import type { components } from '$lib/api/schema';
import { setHidden } from './screens';

type System = Partial<Pick<components['schemas']['SystemInfo'], 'connections'>>;

/**
 * The screens `/system` says can't act: Companions and Workers, each when its row reads `off` with no
 * count, which is how the server says it's off for this run (`off` with a count of 0 is on, with none
 * installed) or left out of this release.
 */
export function hiddenBy(system: System): string[] {
	return ['companions', 'workers'].filter((id) => {
		const row = system.connections?.find((c) => c.kind === id);
		return row?.state === 'off' && row.count === null;
	});
}

let asked: Promise<readonly string[]> | undefined;
/**
 * The screens that can't act in this run, read from `/system` once per page load (screens.ts
 * `setHidden`). Until it answers, and on a failure, none: a failure is forgotten, so the next
 * Settings visit asks again.
 */
export function checkAvailable(): Promise<readonly string[]> {
	asked ??= api.get('/system').then(
		(s) => {
			const ids = hiddenBy(s);
			setHidden(ids);
			return ids;
		},
		() => {
			asked = undefined;
			return [];
		}
	);
	return asked;
}

/** Tests only: nothing asked yet, nothing hidden. */
export function forgetAvailable(): void {
	asked = undefined;
	setHidden([]);
}
