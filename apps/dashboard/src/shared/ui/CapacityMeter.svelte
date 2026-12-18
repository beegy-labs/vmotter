<script>
  let { value, total, label } = $props();
</script>

{#if Number.isFinite(value) && Number.isFinite(total) && total > 0 && value >= 0}
  <progress aria-label={label} max={total} value={Math.min(value, total)}
    aria-valuetext={`${value} / ${total}`}></progress>
{/if}

<style>
  progress { display: block; width: 100%; height: .5rem; accent-color: var(--accent); }
</style>
