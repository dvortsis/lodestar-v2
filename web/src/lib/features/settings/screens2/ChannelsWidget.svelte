<script lang="ts">
	// A list of choices from a fixed set (`digest_channels`, the notification routes): one checkbox
	// each, standing in for the JSON fallback the schema's enum array would get. The options are
	// the schema's own, in its order.
	import { m } from '$lib/paraglide/messages.js';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import type { WidgetProps } from '../form/widgets';
	import { channelLabel, CHOICES } from './channels';

	let { form, key, controlProps }: WidgetProps = $props();
	const f = $derived(form.field(key));
	const options = $derived(CHOICES[f.spec.name] ?? []);
	const chosen = $derived(Array.isArray(f.value) ? (f.value as unknown[]) : []);
	// A route sends to a webhook only once it has a signing secret (X-notify-dispatch-b): until
	// then its box is off and says why. One already chosen stays so it can be cleared.
	const route = $derived(f.spec.name.startsWith('route_'));
	const signed = $derived(form.field('notifications.webhook_secret').secretSet);
	const waiting = $derived(route && !signed);
	// The digest's RSS feed isn't sent yet (the dispatcher has no RSS channel): its box is off and
	// says so (X-aud-inactive-cta). One already saved stays, so it can be cleared and ticked again.
	const inactive = (option: string) => f.spec.name === 'digest_channels' && option === 'rss';
	function toggle(option: string, on: boolean) {
		const next = options.filter((o) => (o === option ? on : chosen.includes(o)));
		form.set(key, next);
	}
</script>

<div
	role="group"
	aria-labelledby={controlProps['aria-labelledby']}
	aria-describedby={controlProps['aria-describedby']}
	class="flex flex-wrap gap-4"
>
	{#each options as option (option)}
		<Checkbox
			label={inactive(option) ? m.settings_screen_channel_rss_inactive() : channelLabel(option)}
			checked={chosen.includes(option)}
			disabled={f.locked ||
				(waiting && option === 'webhook' && !chosen.includes(option)) ||
				(inactive(option) && ![f.saved, chosen].flat().includes(option))}
			onchange={(e) => toggle(option, e.currentTarget.checked)}
		/>
	{:else}
		<p class="text-muted-text">{m.settings_screen_channels_none()}</p>
	{/each}
</div>
{#if waiting && options.includes('webhook')}
	<p class="text-small text-muted-text">{m.settings_screen_webhook_needs_secret()}</p>
{/if}
