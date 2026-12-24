<script>
  import HistoryPeriod from '../../shared/charts/HistoryPeriod.svelte';
  import StoredHistory from './StoredHistory.svelte';

  let { api, t, clusters = [], servers = [] } = $props();
  let selected = $state('all');
  let hours = $state(1);
  let physical = $state();
  let vks = $state();
  const views = { all: 'Physical hosts and VKS', physical: 'Physical servers', vks: 'VKS nodes' };

  export function refresh() {
    physical?.refresh();
    vks?.refresh();
  }
</script>

<div class="history-controls">
  <label>{t('Monitoring scope')}
    <select bind:value={selected}>
      {#each Object.entries(views) as [id, name]}<option value={id}>{t(name)}</option>{/each}
    </select>
  </label>
  <HistoryPeriod {t} windows={[1, 6, 24]} bind:hours />
</div>
<div class="history-layout">
  <div class="history-panels" class:combined={selected === 'all'}>
    {#if selected === 'all' || selected === 'physical'}
      <StoredHistory bind:this={physical} {api} {t} kind="physical" hours={hours} {servers} embedded />
    {/if}
    {#if selected === 'all' || selected === 'vks'}
      <StoredHistory bind:this={vks} {api} {t} kind="vks" {clusters} hours={hours} embedded />
    {/if}
  </div>
</div>

<style>
  .history-controls { display: flex; align-items: end; flex-wrap: wrap; gap: .75rem; margin: .85rem 0; }
  label { flex: 1 1 12rem; max-width: 18rem; }
  .history-layout { container-type: inline-size; }
  @container (min-width: 66rem) {
    .history-panels.combined { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 1rem; }
  }
</style>
