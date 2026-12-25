<script>
  let { api, t } = $props();
  const path = '/api/settings/vks/control-plane-hosts';
  let hosts = $state(null);
  let locations = $state([]);
  let busy = $state(false);
  let error = $state('');
  let registration = $state(null);
  let review = $state(null);
  let returning = $state(null);
  let reference = $state('');
  let region = $derived(locations.find(row => row.scope === 'region' && row.target === registration?.region_id));
  let zones = $derived(locations.filter(row => row.scope === 'zone' && row.target && row.parent === region?.label));
  const states = { available: 'Available', registered: 'Verification required', quarantined: 'Quarantined', assigned: 'Assigned', retired: 'Retired' };

  function status(host) {
    if (host.internal_vm_retired) return 'retired';
    if (host.state === 'quarantined') return 'quarantined';
    if (host.cluster_id) return 'assigned';
    return host.state === 'eligible' && host.verification_current ? 'available' : 'registered';
  }

  async function run(action) {
    if (busy) return;
    error = '';
    busy = true;
    try { await action(); }
    catch (failure) { error = t(failure.message); }
    finally { busy = false; }
  }

  function load() {
    return run(async () => { hosts = await api(path); });
  }

  function beginRegistration() {
    return run(async () => {
      locations = (await api('/api/settings/vks/quotas')).policies;
      review = null;
      returning = null;
      registration = { machine_id: '', management_address: '', host_key_fingerprint: '',
        region_id: '', zone_id: '', kubernetes_version: '', internal_vm_job_id: '' };
    });
  }

  function beginReview(host, eligible) {
    registration = null;
    returning = null;
    review = { host, eligible };
    reference = '';
  }

  function register(event) {
    event.preventDefault();
    return run(async () => {
      await api(path, { method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ ...registration, internal_vm_job_id: registration.internal_vm_job_id.trim() || null }) });
      registration = null;
      hosts = await api(path);
    });
  }

  function saveReview(event) {
    event.preventDefault();
    if (!reference.trim()) return;
    return run(async () => {
      await api(path + '/' + review.host.id, {
        method: 'PUT', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ revision: review.host.revision, eligible: review.eligible, reference: reference.trim() }),
      });
      review = null;
      hosts = await api(path);
    });
  }

  function beginReturn(host) {
    registration = null;
    review = null;
    returning = { host, machine_id: '', host_key_fingerprint: '', reference: '' };
  }

  function returnHost(event) {
    event.preventDefault();
    return run(async () => {
      const { host, machine_id, host_key_fingerprint, reference } = returning;
      await api(path + '/' + host.id + '/return', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ revision: host.revision, operation_id: host.return_operation_id,
          machine_id: machine_id.trim(), host_key_fingerprint: host_key_fingerprint.trim(), reference: reference.trim() }),
      });
      returning = null;
      hosts = await api(path);
    });
  }
</script>

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('VKS control plane hosts')}</h2>
    <div class="action-list">
      <button type="button" class="secondary" disabled={busy} onclick={load}>{t(hosts ? 'Refresh' : 'Load hosts')}</button>
      <button type="button" class="primary" disabled={busy || !!registration} onclick={beginRegistration}>{t('Register host')}</button>
    </div>
  </div>
  {#if error}<p class="error report-text" role="alert">{error}</p>{/if}
  {#if registration}
    <form class="controls" onsubmit={register}>
      <label>{t('Machine UUID')} <input required type="text" bind:value={registration.machine_id} /></label>
      <label>{t('Private management IP')} <input required type="text" bind:value={registration.management_address} /></label>
      <label>{t('SSH host key fingerprint')} <input required type="text" placeholder="SHA256:…" bind:value={registration.host_key_fingerprint} /></label>
      <label>{t('Region')}
        <select required bind:value={registration.region_id} onchange={() => { registration.zone_id = ''; }}>
          <option value="">{t('Select region')}</option>
          {#each locations.filter(row => row.scope === 'region' && row.target && row.label) as row (row.target)}
            <option value={row.target}>{row.label}</option>
          {/each}
        </select>
      </label>
      <label>{t('Zone')}
        <select required bind:value={registration.zone_id} disabled={!region}>
          <option value="">{t('Select zone')}</option>
          {#each zones as row (row.target)}<option value={row.target}>{row.label}</option>{/each}
        </select>
      </label>
      <label>{t('Kubernetes version')} <input required type="text" placeholder="1.38.0" bind:value={registration.kubernetes_version} /></label>
      <label>{t('Dedicated internal VM job ID')} <input type="text" bind:value={registration.internal_vm_job_id} /></label>
      <button type="submit" disabled={busy}>{t('Register host')}</button>
      <button type="button" class="secondary" onclick={() => { registration = null; }}>{t('Cancel')}</button>
    </form>
  {/if}
  {#if returning}
    <form class="controls" onsubmit={returnHost}>
      <strong>{returning.host.management_address}</strong>
      <label>{t('New machine UUID')} <input required bind:value={returning.machine_id} /></label>
      <label>{t('New SSH host key fingerprint')} <input required placeholder="SHA256:…" bind:value={returning.host_key_fingerprint} /></label>
      <label>{t('Reimage record reference')} <input required maxlength="512" bind:value={returning.reference} /></label>
      <button type="submit" disabled={busy || !returning.reference.trim()}>{t('Verify and return host')}</button>
      <button type="button" class="secondary" onclick={() => { returning = null; }}>{t('Cancel')}</button>
      <p class="muted">{t('Complete the reimage and register the new SSH identity in the management inventory before returning this host.')}</p>
    </form>
  {/if}
  {#if review}
    <form class="controls" onsubmit={saveReview}>
      <strong>{review.host.management_address}</strong>
      <label>{t(review.eligible ? 'Verification record reference' : 'Quarantine reason')}
        <input required type="text" maxlength="512" bind:value={reference} />
      </label>
      <button type="submit" disabled={busy || !reference.trim()}>{t(review.eligible ? 'Record verification' : 'Quarantine host')}</button>
      <button type="button" class="secondary" onclick={() => { review = null; }}>{t('Cancel')}</button>
      {#if review.eligible}
        <p class="muted">{t('Verify the host identity, worker network access and availability before recording verification.')}</p>
      {/if}
    </form>
  {/if}
  {#if hosts?.length}
    <div class="table-scroll">
      <table>
        <thead><tr><th scope="col">{t('Host')}</th><th scope="col">{t('Location')}</th>
          <th scope="col">{t('Kubernetes version')}</th><th scope="col">{t('Status')}</th>
          <th scope="col">{t('Last verified')}</th><th scope="col">{t('Actions')}</th></tr></thead>
        <tbody>
          {#each hosts as host (host.id)}
            <tr>
              <td>{host.management_address}<div class="muted">{host.machine_id}</div></td>
              <td>{host.region} / {host.zone}</td><td>{host.kubernetes_version}</td>
              <td>{t(states[status(host)])}</td>
              <td>{host.verified_at ? new Date(host.verified_at).toLocaleString() : '—'}</td>
              <td>
                {#if !host.cluster_id && !host.internal_vm_retired}
                  <button type="button" class="secondary" disabled={busy} onclick={() => beginReview(host,true)}>{t('Record verification')}</button>
                {/if}
                {#if host.return_operation_id}
                  <button type="button" class="secondary" disabled={busy} onclick={() => beginReturn(host)}>{t('Verify and return host')}</button>
                {/if}
                {#if host.state !== 'quarantined' && !host.internal_vm_retired}
                  <button type="button" class="secondary" disabled={busy} onclick={() => beginReview(host,false)}>{t('Quarantine host')}</button>
                {/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else if hosts}
    <p class="empty">{t('No control plane hosts registered.')}</p>
  {/if}
</section>

<style>
  .controls { display: flex; flex-wrap: wrap; align-items: end; gap: .7rem; padding: 1rem; }
  .controls label { display: grid; gap: .35rem; }
  .controls p { flex-basis: 100%; margin: 0; }
  .report-text { padding: .75rem 1rem; }
</style>
