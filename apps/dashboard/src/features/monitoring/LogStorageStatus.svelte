<script>
  import CapacityMeter from '../../shared/ui/CapacityMeter.svelte';
  import { observationOptions, observationRefreshMs } from "../../shared/observability/observation.js";
  import { onMount } from 'svelte';
  import { formatBytes } from '../../shared/format/format-metrics.js';

  let { api, t } = $props();
  let report = $state(null);
  let busy = $state(false);
  let error = $state('');
  let denied = $state(false);
  let controller;

  async function refresh() {
    if (busy || denied) return;
    controller = new AbortController();
    const request = controller;
    busy = true;
    try {
      report = await api('/api/monitor/log-storage', observationOptions(request.signal));
      error = '';
    } catch (failure) {
      if (request.signal.aborted) return;
      denied = failure.status === 403;
      if (denied) report = null;
      error = denied ? 'You do not have permission to view this resource.' : failure.message;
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
        <table class="admin-table" role={'table'}>
          <thead><tr><th>{t('Disk')}</th><th>{t('Free space')}</th><th>{t('Total capacity')}</th><th>{t('Stored log parts')}</th></tr></thead>
          <tbody>
            {#each report.disks.data as disk (disk.name)}
              <tr><th scope="row">{disk.name}</th>
                <td data-label={t('Free space')}>{formatBytes(disk.free_bytes)}
                  <CapacityMeter label={t('Free space')} value={disk.free_bytes} total={disk.total_bytes} />
                </td><td data-label={t('Total capacity')}>{formatBytes(disk.total_bytes)}</td>
                <td data-label={t('Stored log parts')}>{formatBytes(disk.log_bytes)}</td></tr>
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
