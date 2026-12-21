// @vitest-environment node
// Start here's Backups row opens the guide's backup section (X-aud-backup-truthful): the address
// names a chapter that exists and a heading in it, so a renamed section fails here, not for a user.
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { expect, it } from 'vitest';
import { BACKUP_GUIDE } from './logic';

const guide = fileURLToPath(new URL('../../../../../../docs/user/', import.meta.url));

/** GitHub's heading anchor: lower case, punctuation dropped, spaces as hyphens. */
const slug = (heading: string) =>
	heading
		.trim()
		.toLowerCase()
		.replace(/[^\p{L}\p{N}\s-]/gu, '')
		.replace(/\s/g, '-');

it('opens a heading of a chapter in the guide, on the project repository', () => {
	const prefix = 'https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/';
	expect(BACKUP_GUIDE.startsWith(prefix)).toBe(true);
	const [file, anchor] = BACKUP_GUIDE.slice(prefix.length).split('#');
	expect(file).toBe('03-keep-lodestar-safe.md');
	const headings = readFileSync(guide + file, 'utf8')
		.split('\n')
		.filter((line) => /^#{1,6} /.test(line))
		.map((line) => slug(line.replace(/^#+ /, '')));
	expect(anchor).toBe('37-back-up-and-restore');
	expect(headings).toContain(anchor);
});
