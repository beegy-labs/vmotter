<script>
  import { onMount } from 'svelte';
  import ManagedClusterDetails from './ManagedClusterDetails.svelte';

  let { api, t, readOnly = false } = $props();
  let clusters = $state(null);
  let pending = $state(new Set());
  let busy = $state(false);
  let error = $state('');
  let listError = $state('');
  let placementError = $state('');
  let placementReason = $state(null);
  const placementMessages = {
    admission_disabled: 'Managed VKS creation has not been enabled.',
    operator_required: 'This account cannot create clusters.',
    no_approved_network: 'No network is enabled for managed VKS.',
    no_available_control_plane: 'No control plane capacity is available for a new cluster.',
    user_limit: 'You have reached your cluster limit.',
    zone_limit: 'The available zones have reached their cluster limit.',
    cluster_limit: 'The cluster limit has been reached.',
  };
  let search = $state('');
  let notice = $state('');
  let options = $state([]);
  let name = $state('');
  let placement = $state('');
  let selected = $state('');
  let history = $state(false);
  let showCreate = $state(false);
  let creating = $state(false);
  let previousCreate;
  let canCreate = $derived(!readOnly && options.length > 0);
  let active = $derived(clusters?.find(cluster => cluster.id === selected));
  let listedClusters = $derived(clusters?.filter(cluster => (cluster.observed_state === 'absent') === history));
  let visibleClusters = $derived(listedClusters?.filter(cluster =>
    cluster.name.toLowerCase().includes(search.trim().toLowerCase())));
  onMount(() => {
    restoreCluster();
    void load();
  });

  function openCluster(id) {
    if (selected === id) return;
    selected = id;
    const url = new URL(location.href);
    if (id) url.searchParams.set('cluster', id);
    else url.searchParams.delete('cluster');
    window.history.pushState(window.history.state, '', url);
  }

  function restoreCluster() {
    selected = new URLSearchParams(location.search).get('cluster') ?? '';
  }

  $effect(() => {
    if (!clusters?.some(cluster => ['queued', 'running'].includes(cluster.operation_state))) return;
    const timer = setInterval(() => { if (!creating) void load(false); }, 15_000);
    return () => clearInterval(timer);
  });

  const states = {
    unknown: 'Pending', provisioning: 'Provisioning in progress', ready: 'Ready',
    degraded: 'Needs attention', retiring: 'Deletion in progress', absent: 'Deletion recorded',
  };

  async function load(includeOptions = true) {
    if (busy) return;
    busy = true;
    listError = '';
    if (!readOnly && includeOptions) placementError = '';
    try {
      const [list, placements] = await Promise.allSettled([
        api('/api/vks/clusters'),
        !readOnly && includeOptions ? api('/api/vks/options?status=true') : Promise.resolve(null),
      ]);
      if (list.status === 'fulfilled') clusters = list.value;
      else listError = t(list.reason.message);
      if (placements.status === 'fulfilled') {
        const result = placements.value;
        if (result) {
          options = Array.isArray(result) ? result : result.options;
          placementReason = result.reason ?? null;
          if (options.length === 1) placement = optionId(options[0]);
          else if (!options.some(option => optionId(option) === placement)) placement = '';
        }
      } else {
        options = [];
        placementError = t(placements.reason.message);
      }
    } finally { busy = false; }
  }

  async function create(event) {
    event.preventDefault();
    const candidate = options.find(option => optionId(option) === placement);
    if (readOnly || creating || !name.trim() || !candidate) return;
    const { region_id, vpc_id, zone_id, version } = candidate;
    const body = JSON.stringify({ name: name.trim(), region_id, vpc_id, zone_id, version });
    if (previousCreate?.body !== body) previousCreate = { body, key: crypto.randomUUID() };
    creating = true;
    error = '';
    notice = '';
    try {
      const result = await api('/api/vks/clusters', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', 'Idempotency-Key': previousCreate.key },
        body,
      });
      previousCreate = undefined;
      showCreate = false;
      name = '';
      placement = '';
      history = false;
      search = '';
      if (result?.cluster_id) openCluster(result.cluster_id);
      notice = t('Cluster creation requested.');
      await load();
    } catch (failure) {
      error = t(failure.message);
    } finally {
      creating = false;
    }
  }

  function optionId(option) {
    return [option.vpc_id, option.zone_id, option.version].join('/');
  }

  async function download(cluster) {
    if (pending.has(cluster.id)) return;
    pending = new Set([...pending, cluster.id]);
    error = '';
    notice = '';
    try {
      const issued = await api('/api/vks/clusters/' + cluster.id + '/kubeconfig', { method: 'POST' });
      const blob = new Blob([JSON.stringify(issued.kubeconfig, null, 2)], { type: 'application/yaml' });
      const url = URL.createObjectURL(blob);
      try {
        const trigger = document.createElement('a');
        trigger.href = url;
        trigger.download = 'vmotter-' + cluster.id + '.kubeconfig';
        trigger.click();
      } finally {
        setTimeout(() => URL.revokeObjectURL(url), 1000);
      }
      notice = t('kubeconfig expires at {time}', { time: new Date(issued.expires_at * 1000).toLocaleTimeString() });
      if (issued.web_hostname && !issued.web_gateway_prepared) notice += ' ' + t('The web Gateway is pending setup.');
      return true;
    } catch (failure) {
      error = t(failure.message);
    } finally {
      pending = new Set([...pending].filter(id => id !== cluster.id));
    }
  }

  async function revoke(cluster, credential) {
    if (pending.has(cluster.id)) return;
    pending = new Set([...pending, cluster.id]);
    error = '';
    notice = '';
    try {
      await api('/api/vks/clusters/' + cluster.id + '/credentials/' + credential, { method: 'DELETE' });
      notice = t('kubeconfig revoked.');
      return true;
    } catch (failure) {
      error = t(failure.message);
    } finally {
      pending = new Set([...pending].filter(id => id !== cluster.id));
    }
  }
</script>

<svelte:window onpopstate={restoreCluster} />

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t(active ? 'Cluster details' : history ? 'Deletion history' : 'Clusters')}</h2>
    {#if selected}
      <button type="button" class="secondary" onclick={() => openCluster('')}>{t('Back to clusters')}</button>
    {:else}
      <div class="filter-row">
        {#if !history}
          <button type="button" class="primary" aria-expanded={showCreate && canCreate}
            disabled={busy || creating || !canCreate}
            onclick={() => { showCreate = !showCreate; }}>{t(showCreate && canCreate ? 'Cancel' : 'Create cluster')}</button>
        {/if}
        <button type="button" class="secondary" disabled={creating}
          onclick={() => { history = !history; showCreate = false; search = ''; }}>{t(history ? 'Back to clusters' : 'Deletion history')}</button>
        <button type="button" class="secondary" disabled={busy || creating} onclick={() => load()}>{t('Refresh')}</button>
      </div>
    {/if}
  </div>
  {#if listError}<p class="error panel-text" role="alert">{listError}</p>{/if}
  {#if error}<p class="error panel-text" role="alert">{error}</p>{/if}
  {#if notice}<p class="muted panel-text" role="status">{notice}</p>{/if}
  {#if active}
    {#key active.id}
      <ManagedClusterDetails cluster={active} {api} {t} {readOnly} {download} {revoke} accessPending={pending.has(active.id)} refresh={load} stateLabel={states[active.observed_state] ?? 'Unknown'} />
    {/key}
  {:else if selected}
    {#if clusters && !busy && !listError}<p class="empty">{t('Cluster unavailable.')}</p>{/if}
  {:else if readOnly && !history}
    <p class="panel-text muted">{t('Read only')}</p>
  {:else if showCreate && canCreate && !history}
    <form class="panel-text" onsubmit={create}>
      <div class="form-grid">
        <label>{t('Cluster name')} <input required maxlength="63" bind:value={name} disabled={creating} /></label>
        <label>{t('Placement and Kubernetes version')}
          <select required bind:value={placement} disabled={creating || options.length === 1}>
            <option value="">{t('Select placement')}</option>
            {#each options as option (optionId(option))}
              <option value={optionId(option)}>{option.region} / {option.zone} / {option.vpc} · {option.version}</option>
            {/each}
          </select>
        </label>
      </div>
      <button type="submit" disabled={busy || creating || !placement || !name.trim()}>{t(creating ? 'Submitting request…' : 'Create cluster')}</button>
    </form>
  {/if}
  {#if !selected && !readOnly && !history && !options.length && !busy}
    {#if placementError}
      <p class="panel-text error" role="alert">{placementError}</p>
    {:else if clusters}
      <p class="panel-text muted" role="status">{t(placementMessages[placementReason] ?? 'No eligible cluster placements are available.')}</p>
    {/if}
  {/if}
  {#if !selected && (listedClusters?.length > 5 || search)}
    <div class="list-toolbar">
      <label>{t('Search clusters')} <input type="search" bind:value={search} /></label>
    </div>
  {/if}
  {#if !selected && visibleClusters?.length}
    <div class="table-scroll adaptive-table-panel">
      <table class="adaptive-table clusters">
        <thead><tr><th scope="col">{t('Cluster')}</th>
          <th scope="col">{t('Status')}</th><th scope="col">{t('Cluster access')}</th></tr></thead>
        <tbody>
          {#each visibleClusters as cluster (cluster.id)}
            <tr>
              <td class="identity"><button type="button" class="text-button" onclick={() => openCluster(cluster.id)}>{cluster.name}</button>
                <div class="muted">Kubernetes {cluster.version}</div>
              </td>
              <td>
                <span class="pill status-pill" class:green={cluster.observed_state === 'ready'}
                  class:failed={cluster.observed_state === 'degraded'}>{t(states[cluster.observed_state] ?? 'Unknown')}</span>
                {#if cluster.operation_phase && cluster.operation_phase !== 'complete'}
                  <div class="muted">{t('vks_phase_' + cluster.operation_phase)}</div>
                {/if}
              </td>
              <td class="endpoint" data-label={t('Cluster access')}>
                <span class="resource-id">{cluster.api_endpoint ?? '—'}</span>
                {#if cluster.web_hostname}<div class="muted">{t('Reserved web hostname')} · <span>{cluster.web_hostname}</span></div>{/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {:else if !selected && clusters && !listError}
    <p class="empty">{t(search.trim() ? 'No matching clusters.' : history ? 'No managed cluster deletions recorded.' : 'No managed VKS clusters yet.')}</p>
  {:else if !clusters && busy}
    <p class="panel-text muted" role="status">{t('Loading…')}</p>
  {/if}
</section>

<style>
  .panel-text { margin: 0; padding: .75rem 1rem; }
  .form-grid { align-items: start; }
  form button { margin-top: .85rem; }
  .identity { min-width: 14rem; }
  .endpoint span { word-break: break-all; user-select: all; }
  @container (max-width: 40rem) {
    .clusters tbody tr { grid-template-columns: minmax(0, 1fr) auto; align-items: start; }
    .clusters tbody tr > .identity { grid-column: 1; min-width: 0; }
    .endpoint { grid-column: 1 / -1; }
    .endpoint .muted { margin-top: .35rem; }
  }
</style>
