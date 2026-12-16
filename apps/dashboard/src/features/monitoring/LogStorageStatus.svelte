<script>
  import { observationOptions, observationRefreshMs } from "../../shared/observability/observation.js";
  import { onMount } from 'svelte';
  import { formatBytes } from '../../shared/format/format-metrics.js';

  let { api, t } = $props();
  let report = $state(null);
  let busy = $state(false);
  let error = $state('');
  let controller;

  async function refresh() {
    if (busy) return;
    controller = new AbortController();
    const request = controller;
    busy = true;
    try {
      report = await api('/api/monitor/log-storage', observationOptions(request.signal));
      error = '';
    } catch (failure) {
      if (!request.signal.aborted) error = failure.message;
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    void refresh();
    const timer = setInterval(refresh, observationRefreshMs);
    return () => { clearInterval(timer); controller?.abort(); };
  });
</script>

{#snippet freshness(observation)}
  <p class="muted">
    {#if observation.failed_at}
      {t('Collection failed')}
    {:else if observation.stale}
      {t('Collection delayed')}
    {:else if !observation.observed_at}
      {t('Waiting for observation')}
    {/if}
    {#if observation.observed_at}
      {t('Last successful observation')} · {new Date(observation.observed_at * 1000).toLocaleString()}
    {/if}
  </p>
{/snippet}

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('Log storage status')}</h2>
    <button type="button" class="secondary" onclick={refresh} disabled={busy}>{t('Refresh')}</button>
  </div>
  {#if error}<p class="storage-caption" role="alert">{t(error)}</p>{/if}
  {#if report?.configured}
    <div class="storage-caption">
      <h3>{t('ClickHouse disk capacity')}</h3>
      {@render freshness(report.disks)}
    </div>
    {#if report.disks.data?.length}
      <div class="table-scroll">
        <table>
          <thead><tr><th>{t('Disk')}</th><th>{t('Free space')}</th><th>{t('Total')}</th><th>{t('Stored log parts')}</th></tr></thead>
          <tbody>
            {#each report.disks.data as disk (disk.name)}
              <tr><th>{disk.name}</th><td>{formatBytes(disk.free_bytes)}</td><td>{formatBytes(disk.total_bytes)}</td><td>{formatBytes(disk.log_bytes)}</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <p class="storage-caption muted">{t('No disk measurement yet.')}</p>
    {/if}
    <div class="storage-caption">
      <h3>{t('Recent log writes')}</h3>
      {@render freshness(report.intake)}
      {#if report.intake.data}
        <p>{report.intake.data.rows.toLocaleString()} {t('rows')} · {formatBytes(report.intake.data.bytes)} · {t('Last 5 minutes')}</p>
      {:else}
        <p class="muted">{t('No write measurement for this window.')}</p>
      {/if}
    </div>
  {:else if report}
    <p class="storage-caption muted">{t('Log storage measurement is not configured.')}</p>
  {/if}
</section>

<style>
  .storage-caption { padding: .85rem 1rem; }
  .storage-caption h3 { margin: 0 0 .4rem; }
  .storage-caption p { margin: .25rem 0; }
</style>
