<script>
  import { onMount } from 'svelte';
  import OwnerSelect from '../identity/OwnerSelect.svelte';
  import { loadOwners, ownerName } from '../identity/resource-owners.js';
  let { api, t } = $props();
  const path = '/api/settings/compute/dedicated-hosts';
  let rows = $state(null);
  let owners = $state([]);
  let zones = $state([]);
  let clusters = $state([]);
  let registration = $state(null);
  let selected = $state(null);
  let clusterId = $state('');
  let error = $state('');
  let busy = $state(false);

  async function run(action) {
    if (busy) return;
    busy = true;
    error = '';
    try { await action(); }
    catch (failure) { error = t(failure.message); }
    finally { busy = false; }
  }

  async function load() {
    [rows, owners] = await Promise.all([api(path), loadOwners(api)]);
  }

  function beginRegistration() {
    return run(async () => {
      const { policies } = await api('/api/settings/vks/quotas');
      zones = policies.filter(row => row.scope === 'zone' && row.target);
      selected = null;
      registration = { name: '', project_id: owners.length === 1 ? owners[0].id : '',
        zone_id: zones.length === 1 ? zones[0].target : '', machine_id: '', management_address: '', host_key_fingerprint: '' };
    });
  }

  function change(url, method, body) {
    return api(url, { method, ...(body ? {
      headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    } : {}) });
  }

  function save(event) {
    event.preventDefault();
    return run(async () => {
      await change(path, 'POST', registration);
      registration = null;
      await load();
    });
  }

  function beginReservation(row) {
    return run(async () => {
      const matches = [];
      let next;
      do {
        const query = new URLSearchParams({ search: row.project_id });
        if (next) query.set('after', next);
        const page = await api('/api/settings/vks/clusters?' + query);
        matches.push(...page.items.filter(item => item.project === row.project_id && item.state === 'ready'));
        next = page.next;
      } while (next);
      clusters = matches;
      registration = null;
      selected = row;
      clusterId = '';
    });
  }

  function reserve(event) {
    event.preventDefault();
    return run(async () => {
      await change(path + '/' + selected.id + '/reservation', 'POST', { cluster_id: clusterId });
      selected = null;
      await load();
    });
  }

  function preflight(row) {
    return run(async () => {
      try {
        await change(path + '/' + row.id + '/preflight', 'POST', { cluster_id: row.cluster_id });
      } finally {
        await load();
      }
    });
  }

  function release(row) {
    return run(async () => {
      await change(path + '/' + row.id + '/reservation/' + row.cluster_id, 'DELETE');
      await load();
    });
  }
  onMount(() => { void run(load); });
</script>

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('Dedicated compute hosts')}</h2>
    <div class="action-list">
      <button type="button" class="secondary" disabled={busy} onclick={() => run(load)}>{t(rows ? 'Refresh' : 'Load hosts')}</button>
      <button type="button" class="primary" disabled={busy || !!registration} onclick={beginRegistration}>{t('Register host')}</button>
    </div>
  </div>
  {#if error}<p class="host-message error" role="alert">{error}</p>{/if}
  {#if registration}
    <form class="host-form" onsubmit={save} aria-label={t('Register dedicated host')}>
      <div class="form-grid">
        <label>{t('Host name')}
          <input bind:value={registration.name} required maxlength="63" pattern="[a-z][a-z0-9\-]*" placeholder="worker-eu-01" autocomplete="off" spellcheck="false" />
        </label>
        <OwnerSelect {owners} {t} bind:value={registration.project_id} disabled={busy} />
        <label>{t('Zone')} <select bind:value={registration.zone_id} required>
          <option value="">{t('Select placement')}</option>
          {#each zones as zone (zone.target)}<option value={zone.target}>{zone.parent} / {zone.label}</option>{/each}
        </select></label>
        <label>{t('Private management IP')}
          <input bind:value={registration.management_address} required placeholder="10.20.0.10" inputmode="decimal" autocomplete="off" aria-describedby="dedicated-management-ip-help" />
          <small id="dedicated-management-ip-help" class="muted">{t('Use the private IPv4 address in the management inventory.')}</small>
        </label>
        <label>{t('Machine UUID')}
          <input bind:value={registration.machine_id} required autocomplete="off" spellcheck="false" aria-describedby="dedicated-machine-id-help" />
          <small id="dedicated-machine-id-help" class="muted">/etc/machine-id</small>
        </label>
        <label>{t('SSH host key fingerprint')} <input bind:value={registration.host_key_fingerprint} required placeholder="SHA256:…" /></label>
      </div>
      <div class="host-actions">
        <button type="button" class="secondary" disabled={busy} onclick={() => { registration = null; }}>{t('Cancel')}</button>
        <button type="submit" class="primary" disabled={busy}>{t('Register host')}</button>
      </div>
    </form>
  {/if}
  {#if selected}
    <form class="host-form" onsubmit={reserve}>
      <label>{selected.name} <select aria-label={t('Select a managed cluster')} bind:value={clusterId} required>
        <option value="">{t('Select a managed cluster')}</option>
        {#each clusters as cluster (cluster.id)}<option value={cluster.id}>{cluster.name}</option>{/each}
      </select></label>
      <div class="host-actions">
        <button type="button" class="secondary" disabled={busy} onclick={() => { selected = null; }}>{t('Cancel')}</button>
        <button type="submit" class="primary" disabled={busy || !clusterId}>{t('Reserve for preflight')}</button>
      </div>
    </form>
  {/if}
  {#if rows?.length}
    <div class="table-scroll">
      <table>
        <thead><tr><th scope="col">{t('Server')}</th><th scope="col">{t('Location')}</th><th scope="col">{t('Status')}</th><th scope="col">{t('Actions')}</th></tr></thead>
        <tbody>
          {#each rows as row (row.id)}
            <tr>
              <th scope="row">{row.name}<div class="muted">{ownerName(owners, row.project_id, t)}</div></th>
              <td>{row.region} / {row.zone}<div class="muted">{row.management_address}</div></td>
              <td>
                {row.cluster_id ? t('Preflight reserved') + ' · ' + row.cluster_name : t('Verification required')}
                {#if row.preflight}
                  <details class="setting">
                    <summary>{t('Size')}</summary>
                    <div>{row.preflight.architecture} · {row.preflight.logical_cpus} CPU · {Math.floor(row.preflight.memory_bytes / 2**30)} GiB</div>
                    <div>{t('Root disk available')} · {Math.floor(row.preflight.root_available_bytes / 2**30)} GiB</div>
                  </details>
                  <div>{t(row.preflight.api_tls_reachable ? 'Cluster API TLS verified' : 'Cluster API TLS check failed')}</div>
                  {#if row.preflight.kubernetes_config_present}<div>{t('Kubernetes configuration detected')}</div>{/if}
                {:else if row.preflight_completed_at}
                  <div>{t('Dedicated host preflight failed')}</div>
                {/if}
                {#if row.preflight_completed_at}
                  <small class="muted">{t('Last checked')} · <time datetime={row.preflight_completed_at}>{new Date(row.preflight_completed_at).toLocaleString()}</time></small>
                {/if}
              </td>
              <td>
                {#if row.cluster_id}
                  <button type="button" class="secondary" disabled={busy || row.preflight_running} onclick={() => preflight(row)}>{t('Check SSH and capacity')}</button>
                  <button type="button" class="secondary" disabled={busy} onclick={() => release(row)}>{t('Cancel preflight reservation')}</button>
                {:else}
                  <button type="button" class="secondary" disabled={busy} onclick={() => beginReservation(row)}>{t('Reserve for preflight')}</button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else if rows && !registration}
    <p class="empty">{t('No dedicated hosts registered.')}</p>
  {/if}
</section>

<style>
  .host-form { display: grid; gap: 1rem; padding: 1rem 1.2rem; }
  .host-form + .table-scroll { border-top: 1px solid var(--line); }
  .host-message { margin: 1rem 1.2rem 0; }
  .host-actions { display: flex; justify-content: flex-end; flex-wrap: wrap; gap: .5rem; }
  .host-form .form-grid { align-items: start; }
  .host-form .form-grid > :global(label) { grid-auto-rows: max-content; min-width: 0; }
  .host-form .form-grid :global(:is(input, select)) { block-size: 2.55rem; }
  .host-form label small { font-weight: 400; }
</style>
