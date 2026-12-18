<script>
  let { children, inset = false } = $props();
</script>

<dl class:inset>
  {@render children()}
</dl>

<style>
  dl {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 9rem), 1fr));
    margin: 0 0 1rem;
    background: white;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    overflow: hidden;
  }
  .inset { margin: 1rem; }
  dl > :global(div) {
    padding: .75rem 1rem;
    box-shadow: 0 0 0 1px var(--line);
    overflow-wrap: anywhere;
  }
  dl :global(dt) { color: var(--muted); font-size: .8125rem; }
  dl :global(dd) { margin: .2rem 0 0; font-weight: 700; font-size: 1.125rem; }
</style>
