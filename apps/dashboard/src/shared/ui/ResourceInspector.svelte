<script>
  let { list, detail, close, singleColumnDetail = false } = $props();
  let detailElement = $state();

  function handleKey(event) {
    if (event.key !== 'Escape' || event.defaultPrevented || !detailElement?.contains(event.target)) return;
    if (close) {
      event.preventDefault();
      close();
    }
  }
</script>

<svelte:window onkeydown={handleKey} />

<div class="inspector">
  <div class="inspector-layout" class:has-detail={detail} class:single-column-detail={singleColumnDetail}>
    <div class="inspector-list">{@render list()}</div>
    {#if detail}
      <div class="inspector-detail" bind:this={detailElement}>{@render detail()}</div>
    {/if}
  </div>
</div>

<style>
  .inspector { container-type: inline-size; }
  .inspector-layout { display: grid; align-items: start; gap: 1rem; }
  .inspector-list, .inspector-detail { min-width: 0; }
  @container (min-width: 58rem) {
    .has-detail { grid-template-columns: minmax(0, 1fr) minmax(22rem, 36%); }
  }
  @container (width < 58rem) {
    .has-detail > .inspector-detail { grid-row: 1; }
    .has-detail.single-column-detail > .inspector-list { display: none; }
  }
</style>
