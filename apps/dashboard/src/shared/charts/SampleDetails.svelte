<script>
  let { t, count, children } = $props();
</script>

<details>
  <summary>{t('Recorded samples')} · {count} <small>({t('Latest 12 shown')})</small></summary>
  <div class="table-scroll">{@render children()}</div>
</details>

<style>
  details { border-top: 1px solid var(--line); }
  summary { padding: .75rem 0; }
  summary small { display: inline; }
  .table-scroll :global(td) { white-space: nowrap; }
</style>
