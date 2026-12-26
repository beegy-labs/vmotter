<script>
  import { untrack } from 'svelte';

  let { cluster, api, t, readOnly, download, revoke, accessPending, refresh, stateLabel } = $props();
  let groups = $state(null);
  let operations = $state([]);
  let credentials = $state([]);
  let patches = $state({ operations: [], versions: [] });
  let patchVersion = $state('');
  let maintenanceTime = $state('');
  let rolloutProfiles = $state({});
  const rolloutRequests = new Map();
  let patchRequest;
  let activePatch = $derived(patches.operations.some(item => !['succeeded', 'cancelled'].includes(item.state)));
  let patchLock = $derived(patches.operations.some(item => ['backing_up', 'prepared', 'inspecting'].includes(item.state)));

  let options = $state({ enabled: false });
  let loading = $state(false);
  let section = $state('operations');
  let sectionErrors = $state({});
  const aliasStatus = {
    pending: 'Awaiting domain verification.',
    duplicate: 'Remove duplicate HTTPRoutes for this hostname.',
    conflict: 'This hostname is bound to another route.',
    dns_verified: 'DNS verified. Check the Gateway TLS certificate.',
  };
  const sections = { operations: 'Operation history', access: 'Cluster access', workers: 'VKS worker groups' };
  let working = $state(false);
  let message = $state('');
  let error = $state('');
  let name = $state('');
  let subnet = $state('');
  let profile = $state('');
  let initial = $state(1);
  let targets = $state({});
  let confirmation = $state('');
  let preserve = $state(false);
  let deleteRequest;
  let base = $derived('/api/vks/clusters/' + cluster.id);
  let present = $derived(cluster.desired_state === 'present');
  let canScale = $derived(!readOnly && !patchLock && options.enabled && !sectionErrors.workers && !sectionErrors.operations && cluster.can_manage && present && cluster.observed_state === 'ready');

  $effect(() => {
    // Refresh stored detail as the parent's operation state advances.
    const operation = cluster.operation_state;
    untrack(() => { void load(operation); });
  });

  $effect(() => {
    const maintenance = activePatch || groups?.some(rolloutActive);
    const changing = groups?.some(group => group.awaiting_host || group.provisioning || group.joining || group.reclaiming || group.retiring);
    if (!maintenance && !(section === 'workers' && changing)) return;
    const timer = setInterval(async () => {
      if (document.hidden || working || loading) return;
      if (maintenance || sectionErrors.workers) {
        await Promise.all([load(), refresh(false)]);
        return;
      }
      loading = true;
      try {
        updateWorkers(await api(base + '/worker-groups'));
      } catch (failure) {
        sectionErrors.workers = failure.message;
      } finally {
        loading = false;
      }
    }, 15_000);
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
      const [workerGroups, workerOptions, operationHistory, accessHistory, maintenance] = await Promise.allSettled([
        api(base + '/worker-groups'), api(base + '/worker-options'), api(base + '/operations'), api(base + '/credentials'), api(base + '/control-plane-patches'),
      ]);
      sectionErrors = {
        workers: [workerGroups, workerOptions].find(result => result.status === 'rejected')?.reason.message,
        operations: [operationHistory, maintenance].find(result => result.status === 'rejected')?.reason.message,
        access: accessHistory.status === 'rejected' ? accessHistory.reason.message : null,
      };
      if (workerGroups.status === 'fulfilled') updateWorkers(workerGroups.value);
      options = workerOptions.status === 'fulfilled' ? workerOptions.value : { enabled: false };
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

  function updateWorkers(next) {
    const previous = new Map(groups?.map(group => [group.id, group.desired]));
    groups = next;
    targets = Object.fromEntries(groups.map(group => [group.id,
      targets[group.id] !== undefined && targets[group.id] !== previous.get(group.id)
        ? targets[group.id] : group.desired]));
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

  const groupNamePattern = String.raw`[a-z0-9](?:[a-z0-9\x2d]{0,61}[a-z0-9])?`;
  const profileId = choice => choice.release_id + '/' + choice.template_id;
  let eligibleProfiles = $derived(options.profiles?.filter(choice => choice.subnet_ids.includes(subnet)) ?? []);
  $effect(() => {
    if (eligibleProfiles.length === 1) profile = profileId(eligibleProfiles[0]);
    else if (!eligibleProfiles.some(choice => profileId(choice) === profile)) profile = '';
  });

  async function addGroup(event) {
    event.preventDefault();
    const choice = eligibleProfiles.find(option => profileId(option) === profile);
    if (!canScale || !subnet || !choice || !Number.isInteger(initial)) return;
    if (await mutate('/worker-groups/' + encodeURIComponent(name), 'PUT', {
      subnet_id: subnet, release_id: choice.release_id, template_id: choice.template_id,
      template_revision: choice.revision, desired: initial,
    })) name = '';
  }

  function changeGroup(event, group, remove = false) {
    event.preventDefault();
    const desired = remove ? 0 : targets[group.id];
    if (!canScale || !Number.isInteger(desired) || (!remove && desired === group.desired)) return;
    const path = '/worker-groups/' + encodeURIComponent(group.name);
    if (remove || desired < group.desired) {
      return mutate(path + '/scale-in', 'POST', { group_id: group.id, revision: group.revision, desired, delete_group: remove });
    }
    const { subnet_id, release_id, template_id, template_revision, revision } = group;
    return mutate(path, 'PUT', { subnet_id, release_id, template_id, template_revision, revision, desired });
  }

  function rolloutActive(group) {
    return ['waiting', 'joining', 'draining', 'reverting'].includes(group.rollout?.state);
  }

  function rolloutChoices(group) {
    return options.profiles?.filter(choice => choice.subnet_ids.includes(group.subnet_id)
      && choice.release_id !== group.release_id) ?? [];
  }

  async function rollout(event, group) {
    event.preventDefault();
    const choice = rolloutChoices(group).find(option => profileId(option) === rolloutProfiles[group.id]);
    if (!canScale || activePatch || !choice || rolloutActive(group)) return;
    const payload = { group_id: group.id, revision: group.revision, release_id: choice.release_id,
      template_id: choice.template_id, template_revision: choice.revision };
    const key = JSON.stringify(payload);
    if (!rolloutRequests.has(key)) rolloutRequests.set(key, crypto.randomUUID());
    if (await mutate('/worker-groups/' + encodeURIComponent(group.name) + '/rollouts', 'POST', {
      ...payload, request_id: rolloutRequests.get(key),
    })) {
      delete rolloutProfiles[group.id];
      rolloutRequests.delete(key);
    }
  }

  function maintenanceCanCancel(operation) {
    return ['queued', 'backing_up'].includes(operation.state) ||
      (operation.state === 'prepared' && (operation.upgrade_stage === 'drain' ||
        operation.source_version.split('.')[1] === operation.target_version.split('.')[1]));
  }

  const maintenanceStage = $derived(patches.operations.find(item =>
    item.state === 'prepared' && item.upgrade_stage === 'workers'
  ));

  function retryMaintenanceGroup(groupId) {
    const group = groups?.find(item => item.id === groupId);
    const entry = maintenanceStage?.worker_plan?.find(item => item.group_id === groupId);
    if (!group || !entry || !['cancelled', 'failed'].includes(group.rollout?.state)) return;
    const key = JSON.stringify([maintenanceStage.id, groupId, group.rollout.id]);
    if (!rolloutRequests.has(key)) rolloutRequests.set(key, crypto.randomUUID());
    void mutate('/worker-groups/' + encodeURIComponent(group.name) + '/rollouts', 'POST', {
      request_id: rolloutRequests.get(key), group_id: groupId, revision: group.revision,
      release_id: entry.release_id, template_id: entry.template_id, template_revision: entry.template_revision,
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
      <p class="muted">{t(stateLabel)} · Kubernetes {cluster.version}</p>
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
        {#each groups?.filter(group => ['cancelled', 'failed'].includes(group.rollout?.state) &&
          maintenanceStage.worker_plan?.some(item => item.group_id === group.id)) ?? [] as group (group.id)}
          <button type="button" class="secondary" disabled={loading || working}
            onclick={() => retryMaintenanceGroup(group.id)}>{t('Retry worker rollout')} · {group.name}</button>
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
    <h4>{t('VKS worker groups')}</h4>
    {#if groups?.length}
      <div class="table-scroll adaptive-table-panel">
        <table class="adaptive-table">
          <thead><tr>
            {#each ['Worker group', 'Ready managed workers / target', 'Status'] as label}
              <th scope="col">{t(label)}</th>
            {/each}
            {#if canScale}<th scope="col">{t('Actions')}</th>{/if}
          </tr></thead>
          <tbody>
            {#each groups as group (group.id)}
              <tr>
                <th scope="row">
                  {group.name}
                  {#if group.retiring}<div class="muted">{t('Deletion in progress')}</div>{/if}
                  {#if group.release_enabled === false}<div class="muted">{t('Worker release disabled')}</div>{/if}
                  {#if group.rollout}
                    <div class="muted">{t('vks_rollout_' + group.rollout.state)} · {group.rollout.release_id}</div>
                    {#if group.rollout.reason}<div class="muted">{t('vks_rollout_' + group.rollout.reason)}</div>{/if}
                  {/if}
                </th>
                <td data-label={t('Ready managed workers / target')}>
                  <strong>{group.confirmed_ready ?? '—'} / {group.desired}</strong>
                  <div class="muted">{t('Recorded ready')} · {group.ready}</div>
                </td>
                <td data-label={t('Status')}>
                  {#each [['Awaiting placement', group.awaiting_host], ['Provisioning in progress', group.provisioning],
                    ['Joining', group.joining], ['Reclaiming', group.reclaiming], ['Failed', group.failed]].filter(([, value]) => value) as [label, count]}
                    <div class:error={label === 'Failed'}>{t(label)} · {count}</div>
                  {:else}
                    {#if !group.join_blocked && !group.reclaim_blocked && !group.retiring}
                      {group.desired > 0 && group.confirmed_ready === group.desired ? t('Ready') : '—'}
                    {/if}
                  {/each}
                  {#if group.join_blocked}<div class="error">{t('Joining')} · {t('Blocked workers · {count}', { count: group.join_blocked })}</div>{/if}
                  {#if group.reclaim_blocked}<div class="error">{t('Reclaiming')} · {t('Blocked workers · {count}', { count: group.reclaim_blocked })}</div>{/if}
                </td>
                {#if canScale}
                  <td class="wide">
                    <details open={group.rollout?.state === 'waiting'}>
                      <summary>{t('Edit')}</summary>
                      <form class="group-actions" onsubmit={event => changeGroup(event, group)}>
                        <input type="number" min="0" step="1" required aria-label={t('Desired workers for {name}', { name: group.name })}
                          bind:value={targets[group.id]} disabled={loading || working || group.retiring || rolloutActive(group)} />
                        <button type="submit" class="secondary" disabled={loading || working || group.retiring || rolloutActive(group) || targets[group.id] === group.desired}>{t('Change worker count')}</button>
                        {#if group.desired === 0}
                          <button type="button" class="secondary" disabled={loading || working || group.retiring || rolloutActive(group)} onclick={event => changeGroup(event, group, true)}>{t('Delete empty worker group')}</button>
                        {/if}
                      </form>
                      {#if group.rollout?.state === 'waiting'}
                        <button type="button" class="secondary" disabled={working || loading}
                          onclick={() => mutate('/worker-groups/' + encodeURIComponent(group.name) + '/rollouts/' + group.rollout.id, 'DELETE')}>{t('Cancel worker rollout')}</button>
                      {/if}
                      {#if !activePatch && !group.retiring && !rolloutActive(group) && rolloutChoices(group).length}
                        <form class="group-actions" onsubmit={event => rollout(event, group)}>
                          <select required aria-label={t('Replacement worker release')} bind:value={rolloutProfiles[group.id]} disabled={working}>
                            <option value="">{t('Replacement worker release')}</option>
                            {#each rolloutChoices(group) as choice (profileId(choice))}
                              <option value={profileId(choice)}>{choice.name} · {choice.release_id}</option>
                            {/each}
                          </select>
                          <button type="submit" class="secondary" disabled={working || loading || !rolloutProfiles[group.id]}>{t('Roll out workers')}</button>
                        </form>
                      {/if}
                    </details>
                  </td>
                {/if}
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if groups}
      <p class="muted">{t('No managed worker groups.')}</p>
    {/if}

    {#if canScale && options.subnets?.length && options.profiles?.length}
      <details class="setting">
        <summary>{t('Add worker group')}</summary>
        <form class="detail-form" onsubmit={addGroup}>
          <div class="form-grid">
            <label>{t('Worker group')} <input required maxlength="63" pattern={groupNamePattern} bind:value={name} disabled={working} /></label>
            <label>{t('Subnet')}
              <select required bind:value={subnet} disabled={working || options.subnets.length === 1} onchange={() => { profile = ''; }}>
                <option value="">{t('Select subnet')}</option>
                {#each options.subnets as option (option.id)}<option value={option.id}>{option.zone} / {option.name}</option>{/each}
              </select>
            </label>
            <label>{t('Worker release and template')}
              <select required bind:value={profile} disabled={working || !subnet || eligibleProfiles.length === 1}>
                <option value="">{t('Select worker profile')}</option>
                {#each eligibleProfiles as option (profileId(option))}<option value={profileId(option)}>{option.name} · {option.release_id}</option>{/each}
              </select>
            </label>
            <label>{t('Desired workers')} <input type="number" min="0" step="1" required bind:value={initial} disabled={working} /></label>
          </div>
          <button type="submit" disabled={loading || working || !profile}>{t('Add worker group')}</button>
        </form>
      </details>
    {/if}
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
  .detail-heading, .group-actions { display: flex; flex-wrap: wrap; gap: .6rem; align-items: center; justify-content: space-between; }
  .detail-form { display: grid; gap: .75rem; margin-top: .75rem; }
  .detail-form .form-grid { align-items: start; }
  .detail-form button { justify-self: start; }
  .group-actions { justify-content: flex-start; }
  .group-actions input { width: 5.5rem; }
  .check { display: flex; gap: .6rem; align-items: center; }
  .check input { width: auto; }
  h3, h4 { margin: 0 0 .45rem; }
  p { margin: 0 0 .5rem; }
  code { overflow-wrap: anywhere; }
  code.resource-id { word-break: break-all; }
</style>
