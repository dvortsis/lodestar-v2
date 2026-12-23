<script lang="ts">
	// Why the last start of a companion Lodestar installed failed, and what you can do about it.
	import { m } from '$lib/paraglide/messages.js';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import type { Companion } from './logic';

	interface Props {
		name: string;
		failure: NonNullable<Companion['failure']>;
	}
	let { name, failure }: Props = $props();
	// Its folder there is only for administrators and the service.
	const windows = $derived(/^[a-z]:\\/i.test(failure.file ?? ''));
</script>

<Banner kind="error" title={m.settings_companions_failed({ name })}>
	{#if failure.code === 'login_not_asked'}
		<p>{m.settings_companions_failed_login({ name })}</p>
	{:else if failure.code === 'api_key_missing'}
		<p>{m.settings_companions_failed_key({ name })}</p>
	{:else if failure.code === 'settings_damaged'}
		<p>{m.settings_companions_failed_damaged({ name })}</p>
		<p><code class="break-all font-mono">{failure.file}</code></p>
	{:else if failure.file && failure.setting}
		<p>{m.settings_companions_failed_setting({ name, setting: failure.setting })}</p>
		<ol class="list-decimal pl-6">
			<li>
				{windows
					? m.settings_companions_failed_open_windows()
					: m.settings_companions_failed_open()}
				<code class="break-all font-mono">{failure.file}</code>
			</li>
			<li>
				{m.settings_companions_failed_delete()}
				<code class="font-mono">&lt;{failure.setting}&gt;</code>
			</li>
			<li>{m.settings_companions_failed_again()}</li>
		</ol>
	{:else}
		<p>{m.settings_companions_failed_settings({ name })}</p>
	{/if}
</Banner>
