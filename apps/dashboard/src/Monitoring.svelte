<script>
  let { api, t } = $props();
  let overview = $state(null);
  let count = $state(0);
  let saving = $state(false);
  let error = $state('');

  async function load() {
    try {
      const next = await api('/api/monitoring');
      if (!overview) count = next.vm_count;
      overview = next;
      error = '';
    } catch (failure) {
      error = failure.message;
    }
  }

  async function save(event) {
    event.preventDefault();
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

  $effect(() => {
    void load();
  });
</script>

<header class="page-title">
  <div><h1>{t('Monitoring')}</h1></div>
  <button type="button" class="secondary" onclick={load} disabled={saving}>{t('Refresh')}</button>
</header>

{#if error}<p role="alert">{error}</p>{/if}
{#if overview}
  {#if overview.deployment_error}<p role="alert">{t(overview.deployment_error)}</p>{/if}
  <section class="panel">
    {#if overview.deployment_configured}
      <p>{t('Applied monitoring VMs')} <strong>{overview.applied_vm_count ?? '—'}</strong></p>
    {/if}
    <form onsubmit={save}>
      <label>
        {t('Managed monitoring VMs')}
        <input type="number" min="0" max={overview.max_vms} step="1" required
          bind:value={count} disabled={saving || !overview.region || !overview.max_vms} />
      </label>
      <p class="muted">{t('Set the count to zero to use the existing configuration. Previously provisioned VMs are retained.')}</p>
      <button type="submit" class="primary"
        disabled={saving || !overview.region || !overview.max_vms || count === overview.vm_count}>{t('Save')}</button>
    </form>
  </section>
  {#if overview.machines.length}
    <section class="panel">
      <table>
        <thead><tr><th>{t('Role')}</th><th>{t('Node')}</th><th>{t('Status')}</th><th>{t('Private DNS')}</th></tr></thead>
        <tbody>
          {#each overview.machines as machine (machine.slot)}
            <tr>
              <td>{t(machine.role)}</td>
              <td>{machine.host}</td>
              <td>{t(machine.status)}{#if !machine.selected} · {t('Retained')}{/if}{#if machine.error}<p>{machine.error}</p>{/if}</td>
              <td>{machine.private_dns}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </section>
  {/if}
{/if}
