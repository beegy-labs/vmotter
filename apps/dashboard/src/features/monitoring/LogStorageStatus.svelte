<script>
  import CapacityMeter from '../../shared/ui/CapacityMeter.svelte';
  import { pollObservation } from '../../shared/observability/observation.js';
  import { onMount } from 'svelte';
  import { formatBytes } from '../../shared/format/format-metrics.js';

  let { api, t } = $props();
  const observation = $state({ report: null, busy: false, error: null, denied: false });
  let { report, busy, error: failure, denied } = $derived(observation);
  let error = $derived(denied ? 'You do not have permission to view this resource.' : failure?.message);
  const { refresh, start } = pollObservation(
    observation, options => api('/api/monitor/log-storage', options),
  );
  onMount(start);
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

<section class="panel adaptive-table-panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('ClickHouse disk capacity')}</h2>
    {#if !denied}
      <button type="button" class="secondary" onclick={refresh} disabled={busy}>{t(error ? 'Retry' : 'Refresh')}</button>
    {/if}
  </div>
  {#if busy && !report}<p class="storage-caption" role="status">{t('Loading…')}</p>{/if}
  {#if error}<p class="storage-caption" role="alert">{t(error)}</p>{/if}
  {#if error && report}<p class="storage-caption muted">{t('Showing the last available sample.')}</p>{/if}
  {#if report?.configured}
    <div class="storage-caption">
      {@render freshness(report.disks)}
    </div>
    {#if report.disks.data?.length}
      <div class="table-scroll">
        <table class="adaptive-table" role={'table'}>
          <thead role="rowgroup"><tr role="row"><th role="columnheader" scope="col">{t('Disk')}</th><th role="columnheader" scope="col">{t('Free space')}</th><th role="columnheader" scope="col">{t('Total capacity')}</th><th role="columnheader" scope="col">{t('Stored log parts')}</th></tr></thead>
          <tbody role="rowgroup">
            {#each report.disks.data as disk (disk.name)}
              <tr role="row"><th role="rowheader" scope="row">{disk.name}</th>
                <td role="cell" data-label={t('Free space')}>{formatBytes(disk.free_bytes)}
                  <CapacityMeter label={t('Free space')} value={disk.free_bytes} total={disk.total_bytes} />
                </td><td role="cell" data-label={t('Total capacity')}>{formatBytes(disk.total_bytes)}</td>
                <td role="cell" data-label={t('Stored log parts')}>{formatBytes(disk.log_bytes)}</td></tr>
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
