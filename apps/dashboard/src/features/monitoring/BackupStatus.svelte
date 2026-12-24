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

  function parsedTime(value) {
    const time = new Date(value);
    return value && Number.isFinite(time.getTime()) ? time : null;
  }
</script>

{#snippet timestamp(value, empty = '—')}
  {@const time = parsedTime(value)}
  {#if time}<time datetime={time.toISOString()}>{time.toLocaleString()}</time>
  {:else}<span class="muted">{t(empty)}</span>{/if}
{/snippet}


<section class="panel adaptive-table-panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('Backup and recovery')}</h2>
    {#if !denied}
      <button type="button" class="secondary" onclick={refresh} disabled={busy}>{t(unavailable ? 'Retry' : 'Refresh')}</button>
    {/if}
  </div>
  {#if busy && !status}<p class="status-caption" role="status">{t('Loading…')}</p>{/if}
  {#if unavailable}
    <p class="status-caption" role="status">{t(denied ? 'You do not have permission to view this resource.' : 'Backup status unavailable')}</p>
    {#if status}<p class="status-caption muted">{t('Showing the last available sample.')}</p>{/if}
  {/if}
  {#if status}
    <div class="table-scroll">
      <table class="adaptive-table" role="table">
        <thead role="rowgroup"><tr role="row"><th role="columnheader" scope="col">{t('Storage')}</th><th role="columnheader" scope="col">{t('Last backup completed')}</th><th role="columnheader" scope="col">{t('Backup capture started')}</th><th role="columnheader" scope="col">{t('Status')}</th></tr></thead>
        <tbody role="rowgroup">
          {#each [['ClickHouse', status.clickhouse], ['PostgreSQL', status.postgres]] as [name, report] (name)}
            <tr role="row">
              <th scope="row" role="rowheader">{name}</th>
              <td role="cell" data-label={t('Last backup completed')}>{@render timestamp(report?.last_completed_at)}</td>
              <td role="cell" data-label={t('Backup capture started')}>{@render timestamp(report?.capture_started_at)}</td>
              <td role="cell" data-label={t('Status')}>
                <span class="pill" class:green={report?.status === 'ok'} class:failed={report?.status === 'failed'}>
                  {t(report ? (report.status === 'ok' ? 'Succeeded' : 'Failed') : 'No backup report')}
                </span>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    <dl class="detail-list recovery-details">
      <div>
        <dt>{t('Last restore test')}</dt>
        <dd>
          {@render timestamp(status.restore?.tested_at, 'No restore test recorded')}
          {#if status.restore}
            <span class="pill" class:green={status.restore.status === 'ok'} class:failed={status.restore.status === 'failed'}>
              {t(status.restore.status === 'ok' ? 'Succeeded' : 'Failed')}
            </span>
          {/if}
        </dd>
      </div>
      <div>
        <dt>{t('Verified recovery point')}</dt>
        <dd>{@render timestamp(status.restore?.status === 'ok' ? status.restore.recovery_point_at : null, 'Not yet verified')}</dd>
      </div>
    </dl>
  {/if}
</section>

<style>
  .status-caption { margin: 0; padding: .85rem 1rem; }
  .recovery-details {
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 15rem), 1fr));
    padding: 1rem;
    border-top: 1px solid var(--line);
  }
  .recovery-details dt { margin-bottom: .35rem; }
  .recovery-details dd { display: flex; flex-wrap: wrap; align-items: center; gap: .35rem .6rem; }
</style>
