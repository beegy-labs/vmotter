<script>
  let { items, selected = $bindable(), label, detail, disabled = false } = $props();
</script>

<div class="picker">
  <label>{label}
    <select bind:value={selected}>
      {#each items as item (item.key)}
        <option value={item.key}>{item.label} · {item.value}</option>
      {/each}
    </select>
    {#if detail}{@render detail(selected)}{/if}
  </label>
  <div class="metrics-summary" class:seven={items.length === 7} role="group" aria-label={label}>
    {#each items as item (item.key)}
      <button type="button" aria-pressed={selected === item.key} {disabled} onclick={() => selected = item.key}>
        <span>{item.label}</span><strong>{item.value}</strong>
        {#if detail}{@render detail(item.key)}{/if}
      </button>
    {/each}
  </div>
</div>

<style>
  .picker { container-type: inline-size; margin: .75rem 0; }
  label { display: none; }
  .metrics-summary { display: grid; grid-template-columns: repeat(4, minmax(0,1fr)); gap: .5rem; }
  button { display: grid; align-content: start; gap: .25rem; text-align: start; white-space: normal; overflow-wrap: anywhere; padding: .625rem; }
  button:hover { background: var(--canvas); }
  span { font-size: .8rem; color: var(--muted); font-weight: 500; }
  strong { font-size: .95rem; }
  button[aria-pressed=true] { background: #edf7f3; border-color: var(--accent); color: var(--accent); }
  .seven { grid-template-rows: auto auto; grid-auto-flow: column; }
  .seven button:first-child { grid-row: span 2; align-content: center; }
  @container (min-width: 58rem) {
    .seven { grid-template: auto / repeat(7, minmax(0,1fr)); grid-auto-flow: row; }
    .seven button:first-child { grid-row: auto; align-content: start; }
  }
  @container (max-width: 32rem) {
    .metrics-summary { display: none; }
    label { display: grid; }
  }
</style>
