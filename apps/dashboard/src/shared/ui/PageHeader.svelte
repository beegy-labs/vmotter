<script>
  let { children } = $props();
</script>

<header class="page-title">
  {@render children()}
</header>

<style>
  header.page-title {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: .75rem 1rem;
    flex-wrap: wrap;
    margin-bottom: 1rem;
  }
  header :global(h1) {
    font-size: clamp(1.45rem, 2.2vw, 1.875rem);
    line-height: 1.25;
    letter-spacing: -.035em;
  }
  header :global(p) { margin-top: .3rem; }
  header > :global(*) { min-width: 0; max-width: 100%; }
  header :global(.action-list) { gap: .5rem; }
  @media (max-width: 640px) {
    header.page-title { align-items: start; flex-direction: column; }
    header :global(button) { white-space: normal; overflow-wrap: anywhere; }
  }
</style>
