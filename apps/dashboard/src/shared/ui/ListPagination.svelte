<script>
  let { t, first, last, total, previous, next, busy = false, size, sizes, resize } = $props();
</script>

<div class="pagination">
  {#if sizes}
    <label>
      {t('Rows per page')}
      <select value={size} onchange={event => resize(Number(event.currentTarget.value))}>
        {#each sizes as option (option)}<option value={option}>{option}</option>{/each}
      </select>
    </label>
  {/if}
  <span role="status">{first}–{last} / {total}</span>
  <button type="button" class="secondary" disabled={busy || !previous} onclick={previous}>{t('Previous')}</button>
  <button type="button" class="secondary" disabled={busy || !next} onclick={next}>{t('Next')}</button>
</div>

<style>
  .pagination { display: flex; align-items: center; justify-content: flex-end; flex-wrap: wrap; gap: .6rem; padding: .75rem 1rem; border-top: 1px solid var(--line); }
  label { display: flex; align-items: center; gap: .5rem; }
  span { font-variant-numeric: tabular-nums; }
</style>
