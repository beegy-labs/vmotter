<script>
  import { onMount } from 'svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  let { api, t } = $props();
  let overview = $state(null);
  let count = $state(0);
  let enabled = $state(true);
  let days = $state(3);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state('');

  async function load() {
    if (loading || saving) return;
    loading = true;
    try {
      const next = await api('/api/monitoring');
      if (!overview || count === overview.vm_count) count = next.vm_count;
      if (!overview || (enabled === overview.logs.enabled && days === overview.logs.days)) {
        enabled = next.logs.enabled;
        days = next.logs.days;
      }
      overview = next;
      error = '';
    } catch (failure) {
      error = failure.message;
    } finally {
      loading = false;
    }
  }

  async function saveLogs(event) {
    event.preventDefault();
    if (saving || loading) return;
    if (!overview.applied_logs || !enabled || days < overview.applied_logs.days) {
      if (!window.confirm(t('Logs discarded or expired under this policy cannot be recovered. Continue?'))) return;
    }
    saving = true;
    error = '';
    try {
      overview = await api('/api/monitoring/logs', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ region: overview.region, logs: { enabled, days } })
      });
    } catch (failure) {
      error = failure.message;
    } finally {
      saving = false;
    }
  }

  async function save(event) {
    event.preventDefault();
    if (saving || loading) return;
    saving = true;
    error = '';
    try {
      overview = await api('/api/monitoring', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ vm_count: count })
      });
      count = overview.vm_count;
    } catch (failure) {
      error = failure.message;
    } finally {
      saving = false;
    }
  }

  onMount(() => { void load(); });
</script>

<PageHeader>
  <div><h1>{t('Log storage & gateways')}</h1></div>
  <button type="button" class="secondary" onclick={load} disabled={saving || loading}>{t('Refresh')}</button>
</PageHeader>

{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if overview}
  {#if overview.deployment_error}<p role="alert">{t(overview.deployment_error)}</p>{/if}
  <section class="panel policy">
    <h2>{t('Log storage')} · {overview.region ?? '—'}</h2>
    {#if overview.manage_logs && overview.vm_count > 0}
      {@const applied = overview.applied_logs}
      <div class="applied">
        <span>{t('Last successful deployment')}</span>
        {#if applied}
          <span class="pill" class:green={applied.enabled}>{t(applied.enabled ? 'On' : 'Off')}</span>
          <strong>{applied.days} {t('days')}</strong>
        {:else}<span>{t('Existing gateway policy')}</span>{/if}
        {#if overview.log_policy_requested && (!applied || applied.enabled !== overview.logs.enabled || applied.days !== overview.logs.days)}
          <span class="pill" role="status">{t(overview.deployment_error ? 'Deployment failed' : 'Pending deployment')}</span>
        {/if}
      </div>
      <details class="setting">
        <summary>{t('Edit')}</summary>
        <form class="log-controls" onsubmit={saveLogs}>
          <label>{t('Store incoming logs')} <input type="checkbox" role="switch" bind:checked={enabled} disabled={saving || loading} /> {t(enabled ? 'On' : 'Off')}</label>
          <label>{t('Retention in days')} <input type="number" min="1" max="30" step="1" required bind:value={days} disabled={saving || loading} /></label>
          <button class="primary" disabled={saving || loading || (overview.log_policy_requested && enabled === overview.logs.enabled && days === overview.logs.days)}>{t('Save')}</button>
        </form>
        <p class="muted">{t('After deployment, active gateways discard new logs when off. Existing logs expire in the background. Traces are unchanged.')}</p>
      </details>
    {:else}
      <p class="muted">{t('Log controls require active managed gateways and a deployment runner with manage_logs enabled.')}</p>
    {/if}
  </section>
  <section class="panel policy">
    {#if overview.deployment_configured}
      <p>{t('Applied monitoring VMs')} <strong>{overview.applied_vm_count ?? '—'}</strong></p>
    {/if}
    <details class="setting" open={!overview.deployment_configured}>
      <summary>{t('Managed monitoring VMs')} · {overview.vm_count}</summary>
      <form onsubmit={save}>
        <label>
          {t('Managed monitoring VMs')}
          <input type="number" min="0" max={overview.max_vms} step="1" required
            bind:value={count} disabled={saving || loading || !overview.region || !overview.max_vms} />
        </label>
        <p class="muted">{t('Set the count to zero to use the existing configuration. Previously provisioned VMs are retained.')}</p>
        <button type="submit" class="primary"
          disabled={saving || loading || !overview.region || !overview.max_vms || count === overview.vm_count}>{t('Save')}</button>
      </form>
    </details>
  </section>
  {#if overview.machines.length}
    <section class="panel adaptive-table-panel">
      <div class="table-scroll"><table class="adaptive-table" role="table">
        <thead role="rowgroup"><tr role="row"><th scope="col" role="columnheader">{t('Role')}</th><th scope="col" role="columnheader">{t('Node')}</th><th scope="col" role="columnheader">{t('Status')}</th><th scope="col" role="columnheader">{t('Private DNS')}</th></tr></thead>
        <tbody role="rowgroup">
          {#each overview.machines as machine (machine.slot)}
            <tr role="row">
              <th scope="row" role="rowheader">{t(machine.role)}</th>
              <td role="cell" data-label={t('Node')}>{machine.host}</td>
              <td role="cell" data-label={t('Status')}>{t(machine.status)}{#if !machine.selected} · {t('Retained')}{/if}{#if machine.error}<p>{machine.error}</p>{/if}</td>
              <td role="cell" data-label={t('Private DNS')}>{machine.private_dns}</td>
            </tr>
          {/each}
        </tbody>
      </table></div>
    </section>
  {/if}
{/if}

<style>
  .policy { padding: 1rem; display:grid; gap:1rem }
  .applied { display:flex; flex-wrap:wrap; gap:.65rem; align-items:center; color:var(--muted) }
  .log-controls { padding:1rem; background:var(--canvas); border-radius:.65rem }
  .log-controls button { margin-left:auto }
  @media(max-width:600px){ .log-controls button { width:100% } }
  form { display: flex; flex-wrap: wrap; align-items: center; gap: 1rem; }
  label { display: flex; align-items: center; gap: .55rem; flex-wrap: wrap; }
  input[type=number] { width: 6rem; }
  input[type=checkbox] { appearance:none; width:2.7rem; min-height:1.55rem; padding:3px; margin:0; border:none; border-radius:2rem; background:#67766e; cursor:pointer }
  input[type=checkbox]::before { content:''; display:block; width:1.2rem; height:1.2rem; border-radius:50%; background:white }
  input:checked { background:var(--accent) }
  input:checked::before { margin-left:auto }
  @media(forced-colors:active){ input[type=checkbox] { appearance:auto } }
</style>
