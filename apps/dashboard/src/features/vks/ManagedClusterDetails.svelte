<script>
  import { untrack } from 'svelte';
  import ClusterNodes from './ClusterNodes.svelte';
  import { clusterStateLabel, nodeUpdates } from './managed-cluster.js';

  let { cluster, api, t, readOnly, download, revoke, accessPending, refresh } = $props();
  let inventory = $state(null);
  let adding = $state(false);
  let count = $state(1);
  const nodeRequests = new Map();
  const updates = $derived(nodeUpdates(inventory, options.profiles ?? []));
  const updating = $derived(updates.some(item => item.active));
  let operations = $state([]);
  let credentials = $state([]);
  let patches = $state({ operations: [], versions: [] });
  let patchVersion = $state('');
  let maintenanceTime = $state('');
  let rolloutProfiles = $state({});

  let patchRequest;
  let activePatch = $derived(patches.operations.some(item => !['succeeded', 'cancelled'].includes(item.state)));
  let patchLock = $derived(patches.operations.some(item => ['backing_up', 'prepared', 'inspecting'].includes(item.state)));

  let options = $state({ enabled: false });
  let loading = $state(false);
  let section = $state('nodes');
  let sectionErrors = $state({});
  const aliasStatus = {
    pending: 'Awaiting domain verification.',
    duplicate: 'Remove duplicate HTTPRoutes for this hostname.',
    conflict: 'This hostname is bound to another route.',
    dns_verified: 'DNS verified. Check the Gateway TLS certificate.',
  };
  const sections = { nodes: 'Nodes', access: 'Cluster access', operations: 'Operation history' };
  let working = $state(false);
  let message = $state('');
  let error = $state('');
  let subnet = $state('');
  let profile = $state('');
  let confirmation = $state('');
  let preserve = $state(false);
  let deleteRequest;
  let base = $derived('/api/vks/clusters/' + cluster.id);
  let present = $derived(cluster.desired_state === 'present');
  let canScale = $derived(!readOnly && !patchLock && !updating && options.enabled && !sectionErrors.nodes && !sectionErrors.operations && cluster.can_manage && present && cluster.observed_state === 'ready');

  $effect(() => {
    // Refresh stored detail as the parent's operation state advances.
    const operation = cluster.operation_state;
    untrack(() => { void load(operation); });
  });

  $effect(() => {
    const maintenance = activePatch || updating;
    if (!present || (!maintenance && section !== 'nodes')) return;
    const changing = inventory?.nodes.some(node => ['awaiting_host', 'provisioning', 'joining', 'reclaiming'].includes(node.state));
    const timer = setInterval(async () => {
      if (document.hidden || working || loading) return;
      if (maintenance || sectionErrors.nodes || sectionErrors.operations) {
        await Promise.all([load(), refresh(false)]);
        return;
      }
      try {
        loading = true;
        inventory = await api(base + '/nodes');
      } catch (failure) {
        inventory = null;
        sectionErrors.nodes = failure.message;
      } finally {
        loading = false;
      }
    }, changing || maintenance ? 15_000 : 30_000);
    return () => clearInterval(timer);
  });

  $effect(() => {
    if (section !== 'access' || !cluster.web_hostname || cluster.observed_state !== 'ready') return;
    const timer = setInterval(() => { void refresh(false); }, 30_000);
    return () => clearInterval(timer);
  });

  async function load(operation = cluster.operation_state) {
    if (loading) return;
    loading = true;
    error = '';
    try {
      const [nodeList, nodeOptions, operationHistory, accessHistory, maintenance] = await Promise.allSettled([
        api(base + '/nodes'), api(base + '/node-options'), api(base + '/operations'), api(base + '/credentials'), api(base + '/control-plane-patches'),
      ]);
      sectionErrors = {
        nodes: [nodeList, nodeOptions].find(result => result.status === 'rejected')?.reason.message,
        operations: [operationHistory, maintenance].find(result => result.status === 'rejected')?.reason.message,
        access: accessHistory.status === 'rejected' ? accessHistory.reason.message : null,
      };
      inventory = nodeList.status === 'fulfilled' ? nodeList.value : null;
      options = nodeOptions.status === 'fulfilled' ? nodeOptions.value : { enabled: false };
      if (options.subnets?.length === 1) subnet = options.subnets[0].id;
      else if (!options.subnets?.some(item => item.id === subnet)) subnet = '';
      if (operationHistory.status === 'fulfilled') operations = operationHistory.value;
      if (accessHistory.status === 'fulfilled') credentials = accessHistory.value;
      if (maintenance.status === 'fulfilled') patches = maintenance.value;
      if (operation !== cluster.operation_state) queueMicrotask(() => { void load(); });
    } catch (failure) {
      error = t(failure.message);
    } finally {
      loading = false;
    }
  }

  async function mutate(path, method, data, key) {
    if (working || loading) return false;
    working = true;
    error = '';
    message = '';
    try {
      await api(base + path, {
        method,
        headers: { 'Content-Type': 'application/json', ...(key && { 'Idempotency-Key': key }) },
        body: JSON.stringify(data),
      });
      message = t('Operation requested.');
      await Promise.all([load(), refresh()]);
      return true;
    } catch (failure) {
      error = t(failure.message);
      return false;
    } finally {
      working = false;
    }
  }

  const profileId = choice => choice.release_id + '/' + choice.template_id;
  const eligibleProfiles = $derived(options.profiles?.filter(choice => choice.subnet_ids.includes(subnet)) ?? []);
  const selectedProfile = $derived(eligibleProfiles.find(choice => profileId(choice) === profile));
  $effect(() => {
    if (!selectedProfile) profile = eligibleProfiles.length === 1 ? profileId(eligibleProfiles[0]) : '';
  });

  // A lost response can be retried without provisioning a second set of nodes.
  async function requestNodes(path, data) {
    const key = JSON.stringify([path, data]);
    if (!nodeRequests.has(key)) nodeRequests.set(key, crypto.randomUUID());
    if (!await mutate(path, 'POST', { ...data, request_id: nodeRequests.get(key) })) return false;
    nodeRequests.delete(key);
    return true;
  }

  async function addNodes(event) {
    event.preventDefault();
    if (!canScale || !selectedProfile || !Number.isInteger(count) || count < 1) return;
    if (await requestNodes('/nodes', {
      subnet_id: subnet, release_id: selectedProfile.release_id, template_id: selectedProfile.template_id,
      template_revision: selectedProfile.revision, count,
    })) {
      adding = false;
      count = 1;
    }
  }

  function removeNode(node) {
    if (!canScale || node.state === 'reclaiming') return;
    if (window.confirm(t('Drain and remove this node? Its local disks will be deleted.') +
      '\n\n' + node.name + '\n' + node.zone + ' · ' + node.private_ip)) {
      void mutate('/nodes/' + node.id, 'DELETE');
    }
  }

  function updateNodes(event, update) {
    event.preventDefault();
    const choice = update.choices.find(item => profileId(item) === rolloutProfiles[update.key]);
    if (!canScale || activePatch || !choice) return;
    return requestNodes('/node-updates', {
      node_ids: update.node_ids, revision: update.revision, release_id: choice.release_id,
      template_id: choice.template_id, template_revision: choice.revision,
    });
  }

  function maintenanceCanCancel(operation) {
    return ['queued', 'backing_up'].includes(operation.state) ||
      (operation.state === 'prepared' && (operation.upgrade_stage === 'drain' ||
        operation.source_version.split('.')[1] === operation.target_version.split('.')[1]));
  }

  const maintenanceStage = $derived(patches.operations.find(item =>
    item.state === 'prepared' && item.upgrade_stage === 'workers'
  ));

  function retryMaintenance(update) {
    if (!update.retry || update.retry.patch_id !== maintenanceStage?.id) return;
    const { release_id, template_id, template_revision } = update.retry;
    return requestNodes('/node-updates', {
      node_ids: update.node_ids, revision: update.revision, release_id, template_id, template_revision,
    });
  }

  async function schedulePatch(event) {
    event.preventDefault();
    const runAt = Math.floor(new Date(maintenanceTime).getTime() / 1000);
    if (!patches.versions.includes(patchVersion) || !Number.isSafeInteger(runAt) || activePatch) return;
    const draft = { version: patchVersion, run_at: runAt };
    const identity = JSON.stringify(draft);
    if (patchRequest?.identity !== identity) patchRequest = { identity, id: crypto.randomUUID() };
    if (await mutate('/control-plane-patches', 'POST', { ...draft, request_id: patchRequest.id })) {
      patchVersion = '';
      maintenanceTime = '';
      patchRequest = null;
    }
  }

  function retire(event) {
    event.preventDefault();
    if (!preserve || confirmation !== cluster.name || !cluster.can_delete || !present) return;
    const data = { generation: cluster.generation, confirm_cluster_id: cluster.id, preserve_data: true };
    if (deleteRequest?.generation !== cluster.generation) {
      deleteRequest = { generation: cluster.generation, key: crypto.randomUUID() };
    }
    return mutate('/retirement', 'POST', data, deleteRequest.key);
  }
</script>

<div class="cluster-details" aria-busy={loading || working}>
  <header class="detail-heading">
    <div>
      <h3>{cluster.name}</h3>
      <p class="muted">{t(clusterStateLabel(cluster.observed_state))} · Kubernetes {cluster.version}</p>
    </div>
    <button type="button" class="secondary" disabled={loading || working} onclick={() => Promise.all([load(), refresh()])}>{t('Refresh')}</button>
  </header>

  {#if error}<p class="error" role="alert">{error}</p>{/if}
  {#if message}<p class="muted" role="status">{message}</p>{/if}
  <nav class="action-list" aria-label={t('Cluster details')}>
    {#each Object.entries(sections) as [id, label] (id)}
      <button type="button" class:primary={section === id} class:secondary={section !== id}
        aria-pressed={section === id} onclick={() => { section = id; }}>{t(label)}</button>
    {/each}
  </nav>
  {#if sectionErrors[section]}<p class="error" role="alert">{t(sectionErrors[section])}</p>{/if}

  {#if section === 'operations'}
  <section>
    {#if patches.operations.length || patches.versions.length}
      <h4>{t('Control plane maintenance')}</h4>
      {#each patches.operations as patch (patch.id)}
        <p>{patch.source_version} → {patch.target_version} · {new Date(patch.run_at).toLocaleString()} · {t('vks_patch_' + patch.state)}
          {#if ['prepared', 'inspecting'].includes(patch.state)} · {t('vks_patch_stage_' + patch.upgrade_stage)}{/if}
        </p>
        {#if !readOnly && cluster.can_delete && maintenanceCanCancel(patch)}
          <button class="secondary" type="button" disabled={working || loading}
            onclick={() => mutate('/control-plane-patches/' + patch.id, 'DELETE')}>{t('Cancel Kubernetes upgrade')}</button>
        {/if}
      {/each}
      {#if !readOnly && cluster.can_manage && maintenanceStage}
        {#each updates.filter(update => update.retry?.patch_id === maintenanceStage.id) as update (update.key)}
          <button type="button" class="secondary" disabled={loading || working}
            onclick={() => retryMaintenance(update)}>{t('Retry node update')} · {update.nodes[0].zone} · {update.node_ids.length}</button>
        {/each}
      {/if}
      {#if !readOnly && !sectionErrors.operations && !activePatch && patches.versions.length}
        <details class="setting">
          <summary>{t('Schedule Kubernetes upgrade')}</summary>
          <form class="detail-form" onsubmit={schedulePatch}>
            <label>{t('Kubernetes version')}
              <select required bind:value={patchVersion} disabled={working}>
                <option value="">{t('Select')}</option>
                {#each patches.versions as version}<option value={version}>{version}</option>{/each}
              </select>
            </label>
            <label>{t('Maintenance time')} <input type="datetime-local" required bind:value={maintenanceTime} disabled={working} /></label>
            <button type="submit" disabled={working || loading}>{t('Schedule Kubernetes upgrade')}</button>
          </form>
        </details>
      {/if}
    {/if}
    <h4>{t('Operation history')}</h4>
    {#if !readOnly && present && cluster.can_manage && options.enabled && cluster.operation_phase === 'preflight' && cluster.operation_state === 'failed'}
      <button type="button" class="secondary" disabled={loading || working}
        onclick={() => mutate('/operations/' + cluster.operation_id + '/retry', 'POST', {
          generation: cluster.generation, failed_attempt: cluster.operation_attempts,
        })}>{t('Retry preflight')}</button>
    {/if}
    {#if operations.length}
      <div class="table-scroll adaptive-table-panel">
        <table class="adaptive-table">
          <thead><tr>
            {#each ['Updated at', 'Operation', 'Phase', 'Status', 'Request ID'] as label}
              <th scope="col">{t(label)}</th>
            {/each}
          </tr></thead>
          <tbody>
            {#each operations as operation (operation.id)}
              <tr>
                <td data-label={t('Updated at')}>{new Date(operation.updated_at).toLocaleString()}</td>
                <td data-label={t('Operation')}>{t('vks_operation_' + operation.kind)}</td>
                <td data-label={t('Phase')}>{t('vks_phase_' + operation.phase)}</td>
                <td data-label={t('Status')}>{t('vks_state_' + operation.state)}{#if operation.failure_code}<div class="muted">{t(operation.failure_code)}</div>{/if}</td>
                <td class="wide" data-label={t('Request ID')}><code>{operation.id}</code></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if !loading}
      <p class="muted">{t('No operation recorded.')}</p>
    {/if}
  </section>

  {:else if section === 'access'}
  <section>
    <h4>{t('Cluster access')}</h4>
    {#if cluster.api_endpoint}<p>{t('API endpoint')}<code class="resource-id">{cluster.api_endpoint}</code></p>{/if}
    {#if cluster.web_hostname}<p>{t('Reserved web hostname')}<code class="resource-id">{cluster.web_hostname}</code></p>{/if}
    {#if cluster.web_alias_requests?.length}
      <h5>{t('Custom domain requests')}</h5>
      <ul>
        {#each cluster.web_alias_requests as request (request.hostname + '/' + request.route)}
          <li>
            <code>{request.hostname}</code> · <code>{request.route}</code> ·
            {t(aliasStatus[request.status] ?? aliasStatus.pending)}
            {#if request.status === 'dns_verified'}
              <p>{t('Gateway TLS Secret')} · <code>alias-{request.route}</code></p>
            {:else if request.status === 'pending'}
              <p>CNAME · <code>{request.hostname}</code> → <code>{cluster.web_hostname}</code></p>
              {#if request.txt_name}
                <p>{t('TXT ownership challenge')} · <code>{request.txt_name}</code> → <code>{request.txt_value}</code></p>
              {/if}
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
    {#if present}
      {#if !cluster.api_endpoint || cluster.observed_state !== 'ready'}
        <p class="muted">{t('Kubernetes API access is pending.')}</p>
      {/if}
      <button type="button" class="secondary" disabled={!cluster.api_endpoint || cluster.observed_state !== 'ready' || accessPending}
        onclick={async () => { if (await download(cluster)) await load(); }}>{t('Download kubeconfig')}</button>
      {#if credentials.length}
        <div class="table-scroll adaptive-table-panel credential-history">
          <table class="adaptive-table">
            <thead><tr>
              {#each ['Role', 'Requested at', 'Expires at', 'Status', 'Actions'] as label}
                <th scope="col">{t(label)}</th>
              {/each}
            </tr></thead>
            <tbody>
              {#each credentials as credential (credential.id)}
                <tr>
                  <td data-label={t('Role')}>{t(credential.role === 'operator' ? 'Operator' : 'Viewer')}</td>
                  <td data-label={t('Requested at')}>{new Date(credential.requested_at).toLocaleString()}</td>
                  <td data-label={t('Expires at')}>{new Date(credential.expires_at).toLocaleString()}</td>
                  <td data-label={t('Status')}>{t('vks_credential_' + credential.state)}</td>
                  <td data-label={t('Actions')}>
                    {#if credential.state === 'issued'}
                      <button type="button" class="secondary" disabled={accessPending}
                        onclick={async () => { if (await revoke(cluster, credential.id)) await load(); }}>{t('Revoke kubeconfig')}</button>
                    {:else}—{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {/if}
  </section>

  {:else}
  <section>
    <div class="detail-heading">
      <h4>{t('Nodes')} {#if inventory}· {inventory.nodes.length}{/if}</h4>
      {#if canScale && options.profiles?.length}
        <button type="button" class:secondary={adding} class:primary={!adding} aria-expanded={adding} disabled={working || loading}
          onclick={() => { adding = !adding; }}>{t(adding ? 'Cancel' : 'Add nodes')}</button>
      {/if}
    </div>
    {#if canScale && !options.profiles?.length}
      <p class="muted">{t('No node profiles are available for this cluster.')}</p>
    {:else if canScale && adding}
      <form class="detail-form node-form" onsubmit={addNodes}>
        <div class="form-grid">
          <label>{t('Zone')} · {t('Subnet')}
            <select required disabled={working} bind:value={subnet}>
              <option value="">{t('Select a subnet')}</option>
              {#each options.subnets as location (location.id)}
                <option value={location.id}>{location.zone} · {location.name}</option>
              {/each}
            </select>
          </label>
          <label>{t('Node profile')}
            <select required disabled={working || !subnet} bind:value={profile}>
              <option value="">{t('Select a profile')}</option>
              {#each eligibleProfiles as option (profileId(option))}
                <option value={profileId(option)}>{t(option.name)} · {option.vcpus} vCPU · {option.memory_mib / 1024} GiB · {option.release_id}</option>
              {/each}
            </select>
          </label>
          <label>{t('Nodes to add')}
            <input type="number" min="1" step="1" required bind:value={count} disabled={working} />
          </label>
        </div>
        {#if selectedProfile}
          <p class="muted">{t('Root disk')} · {selectedProfile.root_disk_gib} GiB
            · {t('Data disk')} · {selectedProfile.data_disk_gib} GiB</p>
        {:else if subnet && !eligibleProfiles.length}
          <p class="muted">{t('No compatible node profiles for this subnet.')}</p>
        {/if}
        <button type="submit" class="primary" disabled={loading || working || !selectedProfile || !Number.isInteger(count) || count < 1}>
          {t('Add nodes')}
        </button>
      </form>
    {/if}
    {#if inventory}
      <ClusterNodes nodes={inventory.nodes} observedAt={inventory.observed_at} {t}
        remove={canScale ? removeNode : null} busy={working || loading} />
    {:else if loading}
      <p class="muted">{t('Loading…')}</p>
    {/if}

    {#each updates as update (update.key)}
      {#if update.rollout || (canScale && !activePatch && update.choices.length)}
        <details class="setting" open={update.active}>
          <summary>{t('Node update')} · {update.nodes[0].zone} · {t('Nodes')} {update.node_ids.length}
            {#if update.rollout} · {t('vks_rollout_' + update.rollout.state)}{/if}
          </summary>
          <div class="detail-form">
            <div><strong>{t('Affected nodes')}</strong>
              {#each update.nodes as node (node.id)}
                <div><code>{node.name}</code> · {node.private_ip}</div>
              {/each}
            </div>
            {#if update.rollout}
              <p>{update.rollout.release_id} · {t('vks_rollout_' + update.rollout.state)}
                {#if update.rollout.reason} · {t('vks_rollout_' + update.rollout.reason)}{/if}
              </p>
              {#if !readOnly && cluster.can_manage && update.rollout.state === 'waiting'}
                <button type="button" class="secondary" disabled={working || loading}
                  onclick={() => mutate('/node-updates/' + update.rollout.id, 'DELETE')}>{t('Cancel node update')}</button>
              {/if}
            {/if}
            {#if canScale && !activePatch && update.choices.length}
              <form class="detail-form" onsubmit={event => updateNodes(event, update)}>
                <label>{t('Node image')}
                  <select required disabled={working} bind:value={rolloutProfiles[update.key]}>
                    <option value="">{t('Select an image')}</option>
                    {#each update.choices as choice (profileId(choice))}
                      <option value={profileId(choice)}>{t(choice.name)} · {choice.release_id}</option>
                    {/each}
                  </select>
                </label>
                <button type="submit" disabled={working || loading || !rolloutProfiles[update.key]}>{t('Update nodes')}</button>
              </form>
            {/if}
          </div>
        </details>
      {/if}
    {/each}
  </section>

  {/if}

  {#if section === 'operations' && !readOnly && !sectionErrors.operations && !patchLock && present && cluster.can_delete && options.enabled && !['queued', 'running'].includes(cluster.operation_state)}
    <section>
      <details>
        <summary>{t('Delete managed cluster')}</summary>
        <form class="detail-form" onsubmit={retire}>
          <p>{t('Deletion retires the Kubernetes API, access credentials, and the cluster’s provisioned machines.')}</p>
          <label>{t('Enter the cluster name to confirm')} <input bind:value={confirmation} required disabled={working} /></label>
          <label class="check"><input type="checkbox" bind:checked={preserve} required disabled={working} /> {t('Require verified data preservation before deletion')}</label>
          <button type="submit" class="danger" disabled={loading || working || confirmation !== cluster.name || !preserve}>{t('Request cluster deletion')}</button>
        </form>
      </details>
    </section>
  {/if}
</div>

<style>
  .cluster-details { display: grid; gap: 1rem; padding: 1rem; }
  .cluster-details section { border-top: 1px solid var(--control-border); padding-top: 1rem; min-width: 0; }
  .credential-history { margin-top: .75rem; }
  .wide { grid-column: 1 / -1; }
  .detail-heading { display: flex; flex-wrap: wrap; gap: .6rem; align-items: center; justify-content: space-between; }
  section > .detail-heading { margin-bottom: .75rem; }
  .detail-heading h4 { margin: 0; }
  .detail-form { display: grid; gap: .75rem; margin-top: .75rem; }
  .detail-form .form-grid { align-items: start; }
  .detail-form button { justify-self: start; }
  .node-form { padding: 1rem; margin-bottom: 1rem; background: var(--surface-subtle, #f5f7f9); border-radius: .6rem; }
  .node-form .form-grid { grid-template-columns: repeat(auto-fit, minmax(min(100%, 14rem), 1fr)); }
  .node-form label { min-width: 0; }
  .node-form button { justify-self: end; }
  .setting { margin-top: 1rem; }
  .check { display: flex; gap: .6rem; align-items: center; }
  .check input { width: auto; }
  h3, h4 { margin: 0 0 .45rem; }
  p { margin: 0 0 .5rem; }
  code { overflow-wrap: anywhere; }
  code.resource-id { word-break: break-all; }
</style>
