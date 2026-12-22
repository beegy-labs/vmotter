<script>
  let { rows, manage, allowSsh = true, t, adminSurface, showDetails, openSsh, askDelete, retry, busy, standalone, instanceSearch = $bindable(), instanceStatus = $bindable() } = $props();
  import { instanceState } from './instance-state.js';
  const nameCounts = $derived(standalone.reduce((counts, job) => {
    counts.set(job.name, (counts.get(job.name) ?? 0) + 1);
    return counts;
  }, new Map()));
</script>

{#if rows.length}
  <div class="table-scroll">
    <table class:instance-table={manage || adminSurface} role={manage || adminSurface ? 'table' : undefined}>
      <thead><tr role={manage ? 'row' : undefined}>
        <th role="columnheader" scope="col">{t('Virtual machine')}</th>
        <th role="columnheader" scope="col">{t('Size')}</th>
        <th role="columnheader" scope="col">{t(manage ? 'Private IP' : 'Placement')}</th>
        <th role="columnheader" scope="col">{t('Status')}</th>
        <th role="columnheader" scope="col">{t('Actions')}</th>
      </tr></thead>
      <tbody>
        {#each rows as job (job.id)}
          <tr role={manage ? 'row' : undefined}>
            <td class="instance-name" role="cell">
              {#if manage}
                <button class="text-button" type="button" onclick={() => showDetails(job)}>{job.name}</button>
              {:else}
                <strong>{job.name}</strong>
              {/if}
              <small>{job.image}</small>
              {#if manage && nameCounts.get(job.name) > 1}<small class="mono">{(job.result?.id ?? job.id).slice(0, 8)}</small>{/if}
            </td>
            <td role="cell"><strong>{job.vcpus} vCPU · {job.memory_mib / 1024} GiB</strong><small>{t('Root disk')} {job.root_disk_gib} GiB · {t('Data disk')} {job.data_disk_gib} GiB</small></td>
            <td role="cell">
              {#if manage}
                {#if job.private_ip}<span class="mono">{job.private_ip}</span>
                {:else}{job.can_edit_dns ? t('Waiting for DHCP') : '—'}{/if}
              {:else}
                {job.host === 'auto' && job.automatic ? t('Assigning…') : job.host}
                {#if job.lan}<small>{t('LAN attached')}</small>{/if}
              {/if}
            </td>
            <td class="instance-state" role="cell">
              <span class="pill status-pill" class:green={instanceState(job) === 'Ready'}
                class:failed={['Failed', 'Deletion failed'].includes(instanceState(job))}>
                {t(instanceState(job))}
              </span>
              {#if !manage}
                {@const attempts = job.deletion_state ? job.deletion_attempts : job.creation_attempts}
                {#if attempts}
                  <small>{t('Attempt')} {attempts} · {new Date((job.last_finished_at ?? job.last_started_at) * 1000).toLocaleString()}</small>
                {/if}
                {#if job.deletion_error || job.error}<small class="job-error">{job.deletion_error ?? job.error}</small>{/if}
              {/if}
            </td>
            <td class="instance-actions" role="cell">
              <div class="action-list">
                {#if allowSsh && manage && !job.deletion_state && job.managed_ssh}
                  <button class="secondary" type="button" onclick={() => openSsh(job)} disabled={!job.private_ip} title={job.private_ip ? undefined : t('A private DHCP address is required')}>{t('Open browser SSH')}</button>
                {/if}
                {#if manage && job.result?.id && (!job.deletion_state || job.deletion_state === 'failed')}
                  <button class="quiet danger-text" type="button" onclick={() => askDelete(job)} disabled={busy}>{t(job.deletion_state === 'failed' ? 'Retry deletion' : 'Delete')}</button>
                {/if}
                {#if !manage && ['queued', 'failed', 'running'].includes(job.status)}<button type="button" class="secondary" onclick={() => retry(job.id)} disabled={busy}>{t('Retry')}</button>{/if}
              </div>
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{:else}
  <div class="empty-list">
    <p>{t(manage ? (standalone.length ? 'No instances match this view.' : 'No instances yet.') : 'No provisioning tasks yet.')}</p>
    {#if manage && standalone.length}
      <button type="button" class="secondary" onclick={() => { instanceSearch = ''; instanceStatus = ''; }}>{t('Clear filters')}</button>
    {/if}
  </div>
{/if}
