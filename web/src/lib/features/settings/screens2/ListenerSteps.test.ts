// The step that approves a listener can't load (X-part-missing): the line stands where it would.
import { render, screen } from '@testing-library/svelte';
import { expect, it, vi } from 'vitest';
import '$lib/ui/part/words'; // as the shell has, ahead
import ListenerSteps from './ListenerSteps.svelte';

vi.mock('./listeners.svelte', () => ({
	approvals: { load: async () => {}, refresh: async () => {}, at: () => undefined },
	portOf: () => 8080
}));
vi.mock('./ListenerApproval.svelte', () => {
	throw new Error('did not load');
});

it('says that the approval step could not load', async () => {
	const { component } = render(ListenerSteps, { url: 'http://127.0.0.1:8080' });
	expect(screen.queryByTestId('part-missing')).toBeNull();
	component.take({ ok: false, listener: { port: 8080, id: 'S-1-5-21' } } as never, () => {});
	const line = await screen.findByTestId('part-missing', {}, { timeout: 10_000 });
	expect(line.textContent).toContain("couldn't load");
});
