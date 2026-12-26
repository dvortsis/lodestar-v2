// A part of the page that loads on demand, and what the person sees when its code can't (a dropped
// connection, a server updated since the tab was opened). It is never an uncaught error, and never a
// silent gap: the part's place gets a line, a press gets a message. Both come from words.ts, which
// the shell fetches ahead, so a place that uses this carries only the call.
import type { Component } from 'svelte';

interface Words {
	/** The line. */
	Missing: Component;
	/** Says so in a toast, once however often it's called. */
	say: () => void;
}
export let hand: (words: Words) => void;
const words = new Promise<Words>((resolve) => (hand = resolve));

let gap: Component | undefined;
/**
 * Whether `part`'s answer is the part and not the line. Ask before loading again: newer browsers
 * fetch a failed part anew, so the next time it's wanted it may come.
 */
export const loaded = (c: unknown): boolean => !!c && c !== gap;

/** The line itself, for a place that keeps something of its own (a heading) around it. */
export const missing = () => words.then((w) => (gap = w.Missing));

/** The component `load` brings, or the line that says it couldn't load, to render in its place. */
export const part = <T>(load: Promise<{ default: T }>): Promise<T> =>
	load.then((mod) => mod.default, missing as () => Promise<never>);

/** For a press whose code didn't load. */
export const missed = (): void => void words.then((w) => w.say());
