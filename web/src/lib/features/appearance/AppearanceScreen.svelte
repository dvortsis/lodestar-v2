<script lang="ts">
	// Settings → Preferences → Appearance (§10.10.8, §10.18). Preferences apply at once and can be
	// undone; there is no Save. The theme picker and the custom theme editor load when opened.
	import { onMount, tick, type Component, type ComponentProps } from 'svelte';
	import { ApiError, api } from '$lib/api/client';
	import { resolve } from '$app/paths';
	import Icon from '$lib/kit/Icon.svelte';
	import Colors from '$lib/kit/appearance/Colors.svelte';
	import Segments from '$lib/kit/appearance/Segments.svelte';
	import Skins from '$lib/kit/appearance/Skins.svelte';
	import { SCALES, look } from '$lib/kit/look.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import '$lib/kit/gen/appearance.css';
	import '$lib/kit/appearance/appearance.css';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import type { AdultConfirm } from '../filters/flows/adult.svelte';
	import { SHOW_ADULT_ENV, showAdultOff } from './show-adult';
	import {
		CONTENT,
		DEFAULTS,
		DENSITIES,
		MODES,
		MOTIONS,
		applyLook,
		familyFor,
		load,
		save,
		Unreadable,
		type Appearance,
		type Loaded,
		type Name
	} from './prefs';
	import { applyTheme, loadThemes, markSave, readCustom, writeCustom } from './themes';

	let status = $state<'loading' | 'ready' | 'failed'>('loading');
	let prefs = $state<Appearance>({ ...DEFAULTS });
	/** What the server last confirmed; `prefs` is this plus any change still saving. */
	let saved = $state.raw<Appearance>({ ...DEFAULTS });
	let locks = $state<Loaded['locks']>({});
	let revision = 0;
	let failed = $state(false);
	let themesFailed = $state(false);
	let undo = $state<Partial<Appearance> | null>(null);
	let picker = $state<Component<ComponentProps<typeof import('./ThemePicker.svelte').default>>>();
	let pickerFailed = $state(false);
	let missing = $state(false);
	/** Saves go one at a time, each with the revision the last one returned. */
	let queue: Promise<void> = Promise.resolve();
	let saving = 0;
	/** Changes still queued: a re-read lays them back over the server's values. */
	let pending: Partial<Appearance>[] = [];
	let systemDark = $state(false);
	const dark = $derived(prefs.mode === 'dark' || (prefs.mode === 'system' && systemDark));

	let adult = $state(false);
	let adultLock = $state<string | null>(null);
	let adultKey = $state(0);
	let adultState = $state<'unknown' | 'ready' | 'failed'>('unknown');
	type AdultFlow = Awaited<ReturnType<typeof import('../filters/flows-door').loadAdult>>;
	let adultFlow = $state.raw<{ flow: AdultFlow; confirm: AdultConfirm }>();

	const locked = (n: Name) => n in locks;
	const lockedNames = $derived(
		Object.entries(locks)
			.map(([n, env]) => (env ? `${n} (${env})` : n))
			.join(', ')
	);

	const modeOptions = $derived(
		MODES.map((v) => ({
			value: v,
			label: {
				system: m.appearance_mode_system(),
				light: m.appearance_mode_light(),
				dark: m.appearance_mode_dark()
			}[v]
		}))
	);
	const densityOptions = $derived(
		DENSITIES.map((v) => ({
			value: v,
			label: {
				compact: m.appearance_density_compact(),
				comfortable: m.appearance_density_comfortable(),
				cards: m.appearance_density_cards()
			}[v]
		}))
	);
	const motionOptions = $derived(
		MOTIONS.map((v) => ({
			value: v,
			label: {
				system: m.appearance_motion_system(),
				reduced: m.appearance_motion_reduced(),
				full: m.appearance_motion_full()
			}[v]
		}))
	);

	async function apply(p: Appearance) {
		applyLook(p);
		try {
			themesFailed = false;
			missing = (await applyTheme(p)).missing.some((id) => id.startsWith('custom-'));
		} catch {
			themesFailed = true;
		}
	}

	async function refresh() {
		try {
			const res = await load();
			if (!res) {
				status = 'failed';
				return;
			}
			({ prefs, locks, revision } = res);
			saved = res.prefs;
			for (const p of pending) prefs = { ...prefs, ...p };
			status = 'ready';
			void apply(prefs);
		} catch {
			if (status === 'loading') status = 'failed';
		}
	}

	/** Applies a change at once, then saves it after any save already under way. */
	function change(patch: Partial<Appearance>, undoing = false): Promise<void> {
		const keys = Object.keys(patch) as Name[];
		if (keys.some(locked)) return Promise.resolve();
		const pick = (p: Appearance) =>
			Object.fromEntries(keys.map((k) => [k, p[k]])) as Partial<Appearance>;
		prefs = { ...$state.snapshot(prefs), ...patch } as Appearance;
		failed = false;
		undo = null;
		void apply(prefs);
		markSave(true);
		saving++;
		pending.push(patch);
		queue = queue.then(async () => {
			// What the server held before this change: Undo never restores a value that never saved.
			const was = pick(saved);
			try {
				revision = await save(patch, revision);
				saved = { ...saved, ...patch };
				failed = false;
				// Offered only once nothing later is queued, so Undo always belongs to the latest
				// change. Undoing is a change of its own and isn't itself undoable.
				if (!undoing && saving === 1) undo = was;
			} catch (e) {
				pending = pending.filter((p) => p !== patch);
				// A 2xx that can't be read may have landed: re-read rather than say it failed.
				if (e instanceof Unreadable) return void (await refresh());
				// Put back only the fields this change set, and only if nothing newer replaced them.
				const now = $state.snapshot(prefs) as Record<Name, unknown>;
				for (const k of keys) if (now[k] === patch[k]) now[k] = saved[k];
				prefs = now as unknown as Appearance;
				void apply(prefs);
				if (e instanceof ApiError && e.code === 'stale_revision') await refresh();
				failed = !(e instanceof ApiError && e.status === 401);
			} finally {
				pending = pending.filter((p) => p !== patch);
				saving--;
				markSave(false);
			}
		});
		return queue;
	}

	/** Where each field is changed: focus goes there after Undo, which removes its own button. */
	const at = (field: string) => `[data-field="${field}"] :is([aria-pressed="true"], input)`;
	const CONTROL: Record<Name, string[]> = {
		theme: ['.theme-swatch[aria-pressed="true"]', '.look-find input'],
		theme_dark: ['#ap-dark', '.look-find input'],
		mode: [at('mode')],
		density: [at('density')],
		motion: [at('motion')],
		illustrations: [at('illustrations')]
	};

	function undoLast() {
		const back = undo!;
		undo = null;
		void change(back, true);
		const name = Object.keys(back)[0] as Name;
		void tick().then(() => {
			for (const sel of CONTROL[name]) {
				const el = document.querySelector<HTMLElement>(sel);
				if (el) return el.focus();
			}
		});
	}

	async function loadAdult() {
		try {
			const res = (await api.get('/settings/{section}', CONTENT)) as unknown as {
				fields: { show_adult?: { value?: unknown; env?: string | null; read_only?: boolean } };
			};
			const f = res.fields.show_adult;
			adult = f?.value === true;
			adultLock = f?.env ? f.env : f?.read_only ? SHOW_ADULT_ENV : null;
			adultState = 'ready';
		} catch {
			adultState = 'failed';
		}
	}

	async function toggleAdult(on: boolean) {
		adultState = 'ready';
		let loaded = adultFlow;
		try {
			// The 18+ dialog (Bits UI overlays) and turning it on load with the first turn-on, through
			// the flows' door (X-flows-door-2), so none of the flows is in this first view. Turning it
			// off asks nothing and never waits on that load.
			if (on && !loaded) {
				const flow = await (await import('../filters/flows-door')).loadAdult();
				loaded = adultFlow ??= { flow, confirm: flow.createAdultConfirm() };
			}
		} catch {
			adultState = 'failed';
			adultKey++;
			return;
		}
		const res =
			on && loaded ? await loaded.flow.setShowAdult(on, loaded.confirm) : await showAdultOff();
		if (res.ok) adult = on;
		else if (res.error) adultState = 'failed';
		// Cancelled or failed: the switch shows what the server has.
		if (!res.ok) adultKey++;
	}

	async function openPicker() {
		pickerFailed = false;
		try {
			picker = (await import('./ThemePicker.svelte')).default;
		} catch {
			pickerFailed = true;
		}
	}

	onMount(() => {
		void refresh();
		void loadAdult();
		// "System" follows the device's colour scheme live (§10.18).
		const query = matchMedia('(prefers-color-scheme: dark)');
		systemDark = query.matches;
		const follow = () => {
			systemDark = query.matches;
			if (prefs.mode === 'system') void apply(prefs);
		};
		query.addEventListener('change', follow);
		return () => query.removeEventListener('change', follow);
	});
</script>

<div class="page-bar" data-testid="appearance-screen" aria-busy={status === 'loading'}>
	<header class="page-header">
		<div class="page-heading opened-heading">
			<a class="icon-button look-back" href={resolve('/settings')} aria-label={m.look_back()}
				><Icon name="chevronLeft" /></a
			>
			<div class="opened-title">
				<nav aria-label={m.shell_nav_settings()}>
					<ol>
						<li><a class="link-button" href={resolve('/settings')}>{m.shell_nav_settings()}</a></li>
					</ol>
				</nav>
				<h1 tabindex="-1">{m.appearance_title()}</h1>
			</div>
		</div>
		<!-- A choice applies at once and is kept; the last one can be taken back. -->
		<p role="status" class="look-status">
			{#if undo && !Object.keys(undo).some((n) => locked(n as Name))}
				{m.appearance_saved()}
				<button type="button" class="link-button" onclick={undoLast}>{m.appearance_undo()}</button>
			{/if}
		</p>
	</header>
</div>
<div class="settings-stack look-stack">
	{#if status === 'failed'}
		<Banner kind="error">{m.appearance_load_failed()}</Banner>
	{:else if status === 'ready'}
		{#if lockedNames}<Banner kind="info">{m.appearance_locked({ fields: lockedNames })}</Banner
			>{/if}
		{#if missing}<Banner kind="info">{m.appearance_custom_missing()}</Banner>{/if}
		{#if failed}<Banner kind="error">{m.appearance_save_failed()}</Banner>{/if}
		{#if themesFailed}<Banner kind="error">{m.appearance_picker_failed()}</Banner>{/if}

		<section class="panel">
			<h2>{m.look_skin()}</h2>
			<p class="muted">{m.look_skin_lead()}</p>
			<Skins
				{dark}
				theme={prefs.theme}
				locked={locked('theme')}
				onskin={(to, from, own) => {
					// Who chose the skin's own colours keeps doing so.
					if (own) void change({ theme: `skin-${to}`, theme_dark: '' });
					else if (to !== from && prefs.theme === `skin-${from}`)
						void change({ theme: `skin-${to}` });
				}}
			/>
		</section>

		<section class="panel">
			<h2>{m.look_display()}</h2>
			<div class="look-rows">
				<div>
					<strong>{m.appearance_density()}</strong>
					<Segments
						label={m.appearance_density()}
						field="density"
						options={densityOptions}
						value={prefs.density}
						disabled={locked('density')}
						onchange={(v) => void change({ density: v as Appearance['density'] })}
					/>
				</div>
				<div>
					<div>
						<strong>{m.look_scale()}</strong>
						<p class="muted">{m.look_device()}</p>
					</div>
					<Segments
						label={m.look_scale()}
						field="scale"
						options={SCALES.map((v) => ({
							value: String(v),
							label: m.look_scale_value({ value: String(v) })
						}))}
						value={String(look.scale)}
						onchange={(v) => look.setScale(Number(v))}
					/>
				</div>
				<div>
					<div>
						<strong>{m.appearance_motion()}</strong>
						<p class="muted">{m.appearance_motion_help()}</p>
					</div>
					<Segments
						label={m.appearance_motion()}
						field="motion"
						options={motionOptions}
						value={prefs.motion}
						disabled={locked('motion')}
						onchange={(v) => void change({ motion: v as Appearance['motion'] })}
					/>
				</div>
				<div data-field="illustrations" data-testid="ap-illustrations">
					<div>
						<label class="check-row"
							><input
								type="checkbox"
								checked={prefs.illustrations}
								disabled={locked('illustrations')}
								onchange={(e) => void change({ illustrations: e.currentTarget.checked })}
							/>
							{m.appearance_illustrations()}</label
						>
						<p class="muted">{m.appearance_illustrations_help()}</p>
						{#if (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData}<p
								class="muted"
							>
								{m.appearance_illustrations_save_data()}
							</p>{/if}
					</div>
				</div>
			</div>
		</section>

		<section class="panel" data-field="theme">
			<h2>{m.look_colors()}</h2>
			<p class="muted">{m.look_colors_lead()}</p>
			<Segments
				label={m.look_colors_mode()}
				field="mode"
				options={modeOptions}
				value={prefs.mode}
				disabled={locked('mode')}
				onchange={(v) => void change({ mode: v as Appearance['mode'] })}
			/>
			<Colors
				theme={familyFor(prefs, dark)}
				{dark}
				locked={locked('theme')}
				themes={loadThemes}
				custom={readCustom}
				onpick={(theme) => void change({ theme, theme_dark: '' })}
			/>
			<!-- Custom themes and "another one in the dark": today's picker, with its editor. -->
			<details class="legacy look-editor-box">
				<summary onclick={() => void openPicker()}>{m.look_colors_editor()}</summary>
				{#if picker}
					{@const Picker = picker}
					<Picker
						{prefs}
						{dark}
						locked={locked('theme') || locked('theme_dark')}
						themes={loadThemes}
						custom={readCustom}
						write={writeCustom}
						onpick={(p) => void change(p)}
					/>
				{/if}
				{#if pickerFailed}<Banner kind="error">{m.appearance_picker_failed()}</Banner>{/if}
			</details>
		</section>

		<section class="panel">
			<h2>{m.appearance_adult()}</h2>
			<p class="muted">{m.appearance_adult_help()}</p>
			{#if adultState === 'failed'}<Banner kind="error">{m.appearance_adult_failed()}</Banner>{/if}
			{#if adultLock}<p class="muted">{m.appearance_adult_locked({ variable: adultLock })}</p>{/if}
			{#if adultState !== 'unknown'}
				{#key adultKey}
					<label class="check-row"
						><input
							type="checkbox"
							checked={adult}
							disabled={!!adultLock}
							onchange={(e) => void toggleAdult(e.currentTarget.checked)}
						/>
						{m.appearance_adult_label()}</label
					>
				{/key}
			{/if}
			{#if adultFlow}<adultFlow.flow.AdultConfirmDialog confirm={adultFlow.confirm} />{/if}
		</section>
	{/if}
</div>
