// Why the cluster's listening port didn't start, in plain words (§19.7), and when it's tried next.
// A copy of Settings → Overview's (settings/overview/logic.ts), kept apart on purpose: sharing one
// module splits it into a chunk of its own and adds ≈ 300 B to Overview's first view. Both switch
// over the generated `step` union, so a new step fails the type check in each until it's handled.
import type { components } from '$lib/api/schema';

type StartFailure = components['schemas']['ClusterStartFailure'];

export type StartReason =
	| 'port_in_use'
	| 'address'
	| 'permission'
	| 'port'
	| 'database'
	| 'secrets'
	| 'certificates'
	| 'server';

/** The reasons whose row says what to change; the others link to the logs. */
export const USER_FIXES: ReadonlySet<StartReason> = new Set([
	'port_in_use',
	'address',
	'permission'
]);

/** The plain-words reason for a start failure: the kind where it says more, else the step. */
export function startReason(f: StartFailure): StartReason {
	switch (f.step) {
		case 'bind':
			if (f.kind === 'addr_in_use') return 'port_in_use';
			if (f.kind === 'addr_not_available') return 'address';
			if (f.kind === 'permission_denied') return 'permission';
			return 'port';
		case 'store':
		case 'pauses':
			return 'database';
		case 'secrets':
			return 'secrets';
		case 'pki':
			return 'certificates';
		case 'server':
			return 'server';
	}
}

/**
 * When a failed start is tried next, for "Trying again in 2 minutes": whole minutes (rounded up),
 * seconds under a minute, and `null` within 45 s ("shortly"). The wait is never over 5 minutes.
 * Kept here, not `formatRelative`, so the shared format chunk every route loads doesn't change.
 */
export function retryIn(
	nextAt: number,
	now: number
): { value: number; unit: 'minute' | 'second' } | null {
	const delta = nextAt - now;
	if (delta < 45) return null;
	if (delta < 60) return { value: Math.round(delta), unit: 'second' };
	return { value: Math.ceil(delta / 60), unit: 'minute' };
}
