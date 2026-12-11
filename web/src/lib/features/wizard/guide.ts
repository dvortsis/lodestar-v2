// The user guide's pages that the wizard links to, on the project's repository. Fixed addresses, as
// Insights' Exceptions uses: the wizard reads nothing from the server for them, and nothing outside
// the app is fetched until the user follows one.
const REPO = 'https://github.com/dvortsis/lodestar-v2/blob/main/docs/';

/** The guide's VPN section: what a VPN hides, and the three routes. */
export const VPN_GUIDE = `${REPO}user/03-keep-lodestar-safe.md#33-use-a-vpn-optional`;

/**
 * The import guide: bitmagnet and Magnetico imports from the command line. The in-app import step
 * waits on B-import-server-2 (§10.10.10); until then the guide covers it.
 */
export const IMPORT_GUIDE = `${REPO}operations.md#importing-from-magnetico-or-bitmagnet`;
