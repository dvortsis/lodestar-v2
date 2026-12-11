import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/svelte';
import { text } from '../testing';
import Button from './Button.svelte';
import IconButton from './IconButton.svelte';
import SegmentedControl from './SegmentedControl.svelte';

describe('Button', () => {
	it('renders each variant and density', () => {
		for (const variant of ['primary', 'secondary', 'quiet', 'danger'] as const) {
			const { unmount } = render(Button, { variant, dense: true, children: text(variant) });
			const button = screen.getByRole('button', { name: variant });
			expect(button.className).toContain('btn-sm');
			unmount();
		}
	});

	// Its type (14/20, or 12/16 dense, at weight 500; I19) is `.btn` in app.css, so no route pays for it in JS; the
	// e2e spec ctl-geometry measures it.
	it('is one of the two control heights: daisyUI md (40 px) or sm (32 px) (I23)', () => {
		for (const dense of [false, true]) {
			const { unmount } = render(Button, { dense, children: text('Save') });
			const classes = screen.getByRole('button', { name: 'Save' }).classList;
			expect(classes).toContain('btn');
			// daisyUI's md button is 40 px and its sm 32 px (design-tokens.md §6); no other size.
			expect(classes.contains('btn-sm')).toBe(dense);
			for (const size of ['xs', 'md', 'lg', 'xl'])
				expect(classes.contains(`btn-${size}`)).toBe(false);
			unmount();
		}
	});

	it('defaults to type=button and fires onclick', async () => {
		const onclick = vi.fn();
		render(Button, { onclick, children: text('Save') });
		const button = screen.getByRole('button', { name: 'Save' });
		expect(button.getAttribute('type')).toBe('button');
		await fireEvent.click(button);
		expect(onclick).toHaveBeenCalledOnce();
	});

	it('loading keeps the label (width), sets aria-busy and ignores clicks, staying focusable', async () => {
		const onclick = vi.fn();
		render(Button, { onclick, loading: true, children: text('Save') });
		const button = screen.getByRole('button', { name: 'Save' });
		expect(button.getAttribute('aria-busy')).toBe('true');
		expect(button.getAttribute('aria-disabled')).toBe('true');
		expect((button as HTMLButtonElement).disabled).toBe(false);
		button.focus();
		expect(document.activeElement).toBe(button);
		await fireEvent.click(button);
		expect(onclick).not.toHaveBeenCalled();
	});

	it('disabled uses the native attribute (browsers then suppress clicks and focus)', () => {
		render(Button, { disabled: true, children: text('Save') });
		const button = screen.getByRole('button', { name: 'Save' });
		expect((button as HTMLButtonElement).disabled).toBe(true);
		expect(button.getAttribute('aria-disabled')).toBeNull();
	});
});

describe('IconButton', () => {
	it('is named by its label and hides the icon', () => {
		render(IconButton, { label: 'Close', children: text('x') });
		const button = screen.getByRole('button', { name: 'Close' });
		expect(button.querySelector('[aria-hidden="true"]')).not.toBeNull();
	});

	it('is a 40 px square, or 32 px dense', () => {
		for (const dense of [false, true]) {
			const { unmount } = render(IconButton, { label: 'Close', dense, children: text('x') });
			const classes = screen.getByRole('button', { name: 'Close' }).classList;
			expect(classes).toContain('btn-square');
			expect(classes.contains('btn-sm')).toBe(dense);
			unmount();
		}
	});
});

describe('SegmentedControl', () => {
	const options = [
		{ value: 'a', label: 'Alpha' },
		{ value: 'b', label: 'Beta', disabled: true },
		{ value: 'c', label: 'Gamma' }
	];

	it('has radiogroup semantics with one tab stop on the checked radio', () => {
		render(SegmentedControl, { options, value: 'c', label: 'Greek' });
		expect(screen.getByRole('radiogroup', { name: 'Greek' })).toBeTruthy();
		const radios = screen.getAllByRole('radio');
		expect(radios.map((r) => r.getAttribute('aria-checked'))).toEqual(['false', 'false', 'true']);
		expect(radios.map((r) => r.getAttribute('tabindex'))).toEqual(['-1', '-1', '0']);
	});

	it('arrow keys move and select, skipping disabled options and wrapping', async () => {
		const onchange = vi.fn();
		render(SegmentedControl, { options, value: 'a', label: 'Greek', onchange });
		const alpha = screen.getByRole('radio', { name: 'Alpha' });
		alpha.focus();
		await fireEvent.keyDown(alpha, { key: 'ArrowRight' });
		expect(onchange).toHaveBeenLastCalledWith('c');
		expect(document.activeElement).toBe(screen.getByRole('radio', { name: 'Gamma' }));
		await fireEvent.keyDown(screen.getByRole('radio', { name: 'Gamma' }), { key: 'ArrowRight' });
		expect(onchange).toHaveBeenLastCalledWith('a');
		await fireEvent.keyDown(screen.getByRole('radio', { name: 'Alpha' }), { key: 'End' });
		expect(onchange).toHaveBeenLastCalledWith('c');
		await fireEvent.keyDown(screen.getByRole('radio', { name: 'Gamma' }), { key: 'ArrowLeft' });
		expect(onchange).toHaveBeenLastCalledWith('a');
	});

	it('is a 40 px group with 32 px options centred inside its inset (I23)', () => {
		render(SegmentedControl, { options, value: 'a', label: 'Greek' });
		const group = screen.getByRole('radiogroup', { name: 'Greek' }).classList;
		expect(group).toContain('min-h-(--control-height)');
		expect(group).toContain('p-0.5');
		for (const radio of screen.getAllByRole('radio')) {
			expect(radio.classList).toContain('min-h-(--control-height-dense)');
			expect(radio.classList).toContain('text-body');
		}
	});

	it('dense: a 32 px group whose 32 px options cover its border edge to edge (I23)', () => {
		render(SegmentedControl, { options, value: 'a', label: 'Greek', dense: true });
		const group = screen.getByRole('radiogroup', { name: 'Greek' }).classList;
		expect(group).toContain('min-h-(--control-height-dense)');
		expect(group).not.toContain('p-0.5');
		for (const radio of screen.getAllByRole('radio')) {
			expect(radio.classList).toContain('min-h-(--control-height-dense)');
			// Over the group's 1 px border, top and bottom, so 32 px tall in a 32 px group.
			expect(radio.classList).toContain('-my-px');
			expect(radio.classList).toContain('rounded-field');
		}
	});

	it('click selects; disabled options do not', async () => {
		const onchange = vi.fn();
		render(SegmentedControl, { options, value: 'a', label: 'Greek', onchange });
		await fireEvent.click(screen.getByRole('radio', { name: 'Beta' }));
		expect(onchange).not.toHaveBeenCalled();
		await fireEvent.click(screen.getByRole('radio', { name: 'Gamma' }));
		expect(onchange).toHaveBeenCalledWith('c');
	});
});
