<script lang="ts">
	let { data } = $props();
	const Chapter = $derived(data.Chapter);
</script>

<Chapter slug={data.slug} />
