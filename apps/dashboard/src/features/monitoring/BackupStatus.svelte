<script>
  import { onMount } from 'svelte';
  import { pollObservation } from '../../shared/observability/observation.js';

  let { api, t } = $props();
  const observation = $state({ report: null, busy: false, error: null, denied: false });
  let { report: status, busy, error: unavailable, denied } = $derived(observation);
  const { refresh, start } = pollObservation(
    observation, options => api('/api/monitor/backup-status', options), 60_000,
  );
  onMount(start);

  function displayTime(value) {
    const time = new Date(value);
    return value && Number.isFinite(time.getTime()) ? time.toLocaleString() : '—';
  }
</script>

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('Backup and recovery')}</h2>
    {#if !denied}
      <button type="button" class="secondary" onclick={refresh} disabled={busy}>{t(unavailable ? 'Retry' : 'Refresh')}</button>
    {/if}
  </div>
  {#if busy && !status}<p role="status">{t('Loading…')}</p>{/if}
  {#if unavailable}
    <p role="status">{t(denied ? 'You do not have permission to view this resource.' : 'Backup status unavailable')}</p>
    {#if status}<p class="muted">{t('Showing the last available sample.')}</p>{/if}
  {/if}
  {#if status}
    <div class="table-scroll">
      <table class="admin-table">
        <thead><tr><th>{t('Storage')}</th><th>{t('Last backup completed')}</th><th>{t('Backup capture started')}</th><th>{t('Status')}</th></tr></thead>
        <tbody>
          {#each [['ClickHouse', status.clickhouse], ['PostgreSQL', status.postgres]] as [name, report] (name)}
            <tr>
              <th scope="row">{name}</th>
              <td>{displayTime(report?.last_completed_at)}</td>
              <td>{displayTime(report?.capture_started_at)}</td>
              <td>{report ? t(report.status === 'ok' ? 'Succeeded' : 'Failed') : '—'}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <p>{t('Last restore test')} · {displayTime(status.restore?.tested_at)}
      {#if status.restore} · {t(status.restore.status === 'ok' ? 'Succeeded' : 'Failed')}{/if}
    </p>
    <p>{t('Verified recovery point')} · {displayTime(status.restore?.status === 'ok' ? status.restore.recovery_point_at : null)}</p>
  {/if}
</section>
