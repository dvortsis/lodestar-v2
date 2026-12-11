import { configure, render, waitFor } from '@testing-library/svelte';
import { beforeEach, describe, expect, it, vi } from 'vitest';

// Waits get the whole deadline a slow CI runner may need.
configure({ asyncUtilTimeout: 10_000 });
vi.setConfig({ testTimeout: 20_000 });

const destroy = vi.fn();
const setSize = vi.fn();
const setData = vi.fn();
const ctor = vi.fn();
vi.mock('uplot', () => ({
	default: class {
		constructor(...args: unknown[]) {
			ctor(...args);
		}
		destroy = destroy;
		setSize = setSize;
		setData = setData;
	}
}));
vi.mock('uplot/dist/uPlot.min.css', () => ({}));

let resizeCb: () => void = () => {};
beforeEach(() => {
	destroy.mockClear();
	setSize.mockClear();
	setData.mockClear();
	ctor.mockClear();
	vi.stubGlobal(
		'ResizeObserver',
		class {
			constructor(cb: () => void) {
				resizeCb = cb;
			}
			observe() {}
			disconnect() {}
		}
	);
});

const props = {
	times: [1761000000, 1761086400, 1761172800],
	series: [{ label: 'Seeders', values: [1, null, 3] }],
	label: 'Seeders over three days',
	unit: 'seeders'
};

describe('LineChart', () => {
	it('loads uPlot lazily, passes gaps through and marks itself ready', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		const { getByTestId } = render(LineChart, props);
		await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
		expect(ctor).toHaveBeenCalledTimes(1);
		const [opts, data] = ctor.mock.calls[0]!;
		expect(data[1]).toEqual([1, null, 3]);
		expect(opts.axes[1].label).toBe('seeders');
		expect(opts.series[0].value(null, 1761000000)).toMatch(/2025/);
	});
	it('resizes with its container and destroys on unmount', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		const { getByTestId, unmount } = render(LineChart, props);
		await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
		resizeCb();
		expect(setSize).toHaveBeenCalled();
		unmount();
		expect(destroy).toHaveBeenCalledTimes(1);
	});
	it('updates data in place and rebuilds only when the shape changes', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		const { getByTestId, rerender } = render(LineChart, props);
		await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
		await rerender({ ...props, series: [{ label: 'Seeders', values: [2, 3, 4] }] });
		await waitFor(() => expect(setData).toHaveBeenCalled());
		expect(setData.mock.calls.at(-1)![0][1]).toEqual([2, 3, 4]);
		expect(ctor).toHaveBeenCalledTimes(1);
		await rerender({ ...props, unit: 'peers' });
		await waitFor(() => expect(ctor).toHaveBeenCalledTimes(2));
		// After a rebuild, new samples still go through setData, not a third build.
		setData.mockClear();
		await rerender({ ...props, unit: 'peers', series: [{ label: 'Seeders', values: [5, 6, 7] }] });
		await waitFor(() => expect(setData).toHaveBeenCalled());
		expect(setData.mock.calls.at(-1)![0][1]).toEqual([5, 6, 7]);
		expect(ctor).toHaveBeenCalledTimes(2);
		expect(destroy).toHaveBeenCalledTimes(1);
	});
	it('uses the full date in the tooltip header and the date for day ticks', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		const { getByTestId } = render(LineChart, { ...props, timeZone: 'UTC' });
		await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
		const [opts] = ctor.mock.calls[0]!;
		expect(opts.series[0].value(null, 1761000000)).toBe('Mon, Oct 20, 2025');
		expect(opts.axes[0].values(null, [1761000000])).toEqual(['Oct 20, 2025']);
		expect(opts.axes[1].values(null, [1200])).toEqual(['1.2K']);
		expect(opts.series[1].value(null, 1200)).toBe('1,200');
	});
	it('drops the time of day from hour ticks once they are whole days apart (P1)', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		// uPlot puts day ticks at the browser's midnight, so this uses the browser's own zone.
		const own = Intl.DateTimeFormat().resolvedOptions().timeZone;
		const { getByTestId } = render(LineChart, { ...props, timeZone: own, bucket: 'hour' });
		await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
		const [opts] = ctor.mock.calls[0]!;
		expect(opts.axes[0].values(null, [1761000000], 0, 50, 6 * 3600)[0]).toMatch(/\d:\d\d/);
		expect(opts.axes[0].values(null, [1761000000], 0, 50, 86400)[0]).not.toMatch(/\d:\d\d/);
	});
	it('keeps the time on day-apart hour ticks when the display zone is not the browser zone', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		const own = Intl.DateTimeFormat().resolvedOptions().timeZone;
		const other = own === 'Asia/Tokyo' ? 'Europe/Berlin' : 'Asia/Tokyo';
		const { getByTestId } = render(LineChart, { ...props, timeZone: other, bucket: 'hour' });
		await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
		const [opts] = ctor.mock.calls[0]!;
		expect(opts.axes[0].values(null, [1761000000], 0, 50, 86400)[0]).toMatch(/\d:\d\d/);
	});
	it('draws again once the product font has loaded, and only once (I24)', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		let loaded: () => void = () => {};
		const load = vi.fn(() => new Promise<void>((r) => (loaded = r)));
		Object.defineProperty(document, 'fonts', {
			configurable: true,
			value: { check: () => false, load }
		});
		try {
			const { getByTestId } = render(LineChart, props);
			await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
			expect(ctor).toHaveBeenCalledTimes(1);
			expect(load).toHaveBeenCalledTimes(1);
			loaded();
			await waitFor(() => expect(ctor).toHaveBeenCalledTimes(2));
			// The face still reads as not loaded (it failed): no second wait, no loop.
			expect(load).toHaveBeenCalledTimes(1);
		} finally {
			delete (document as { fonts?: unknown }).fonts;
		}
	});
	it('draws again when the font load is rejected, and only once (I24)', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		let rejected: (e: unknown) => void = () => {};
		const load = vi.fn(() => new Promise<void>((_r, j) => (rejected = j)));
		Object.defineProperty(document, 'fonts', {
			configurable: true,
			value: { check: () => false, load }
		});
		try {
			const { getByTestId } = render(LineChart, props);
			await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
			expect(ctor).toHaveBeenCalledTimes(1);
			expect(load).toHaveBeenCalledTimes(1);
			rejected(new DOMException('no source', 'NetworkError'));
			await waitFor(() => expect(ctor).toHaveBeenCalledTimes(2));
			// The redraw does not wait again, so a face that never loads cannot loop.
			expect(load).toHaveBeenCalledTimes(1);
		} finally {
			delete (document as { fonts?: unknown }).fonts;
		}
	});
	it('rebuilds when the theme changes', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		const { getByTestId } = render(LineChart, props);
		await waitFor(() => expect(getByTestId('line-chart').dataset.ready).toBe('true'));
		document.documentElement.setAttribute('data-theme', 'nord-dark');
		await waitFor(() => expect(ctor).toHaveBeenCalledTimes(2));
		expect(destroy).toHaveBeenCalledTimes(1);
		document.documentElement.removeAttribute('data-theme');
	});
	it('does not create a chart if unmounted before uPlot loads', async () => {
		const { default: LineChart } = await import('./LineChart.svelte');
		const onerror = vi.fn();
		// A build reads the host's styles first, so an unguarded build is seen
		// here even though, unmounted, it throws before reaching uPlot.
		const styles = vi.spyOn(window, 'getComputedStyle');
		const { unmount } = render(LineChart, { ...props, onerror });
		unmount();
		// Not a timed absence. `dynamicImportSettled` waits for every dynamic
		// import in flight, the chart's own included, whatever order the
		// module runner settles them in. The rest of the chart's load is a
		// chain of promise reactions, and a zero-delay macrotask runs only
		// after every pending reaction. So by then the chart has had its
		// chance to build and didn't (nor did it fail, which would also skip
		// the build).
		await vi.dynamicImportSettled();
		await new Promise((r) => setTimeout(r, 0));
		const builds = styles.mock.calls.length;
		styles.mockRestore();
		expect(builds, 'an unmounted chart started a build').toBe(0);
		expect(ctor).not.toHaveBeenCalled();
		expect(onerror).not.toHaveBeenCalled();
	});
});
