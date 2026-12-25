<script>
  import { sumMeasurements } from '../../shared/format/format-metrics.js';
  import MetricStrip from '../../shared/ui/MetricStrip.svelte';
  import ListPagination from '../../shared/ui/ListPagination.svelte';
  import ResourceInspector from '../../shared/ui/ResourceInspector.svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  import { onMount, tick, untrack } from 'svelte';
  import KubectlAccess from './KubectlAccess.svelte';
  import InstanceMetrics from '../../shared/observability/InstanceMetrics.svelte';

  let monitoredNode = $state(null);
  let workerQuery = $state('');
  let workerFilter = $state('');
  let workerPage = $state(0);
  let metricsTitle = $state();
  let metricsTrigger;
  let workerPageSize = $state(10);
  let groups = $state([]);
  const activeGroups = $derived(groups.filter(entry => !entry.retiring));
  const retiringGroups = $derived(groups.length - activeGroups.length);
  const cleanupLabels = { failed: 'Worker cleanup failed', running: 'Worker cleanup in progress', waiting: 'Waiting for retirement' };
  const failedDeletion = $derived(state?.nodes.find(node => node.deletion_state === 'failed'));
  let groupName = $state('default');
  let newName = $state('');
  let selectedGroup = $derived(groups.find((entry) => entry.name === groupName));
  let groupLabel = $derived(selectedGroup ? qualifiedName(selectedGroup) : groupName);

  function qualifiedName(entry) {
    const project = entry.project_id ?? 'default';
    return `${project === 'default' ? t('Default project') : project} / ${entry.name === 'default' ? t('Legacy worker group') : entry.name}`;
  }
  let suffix = $derived('?group=' + encodeURIComponent(groupName));
  async function selectGroup(name) {
    if (refreshing || busy) return;
    groupName = name;
    state = null;
    await open('overview');
    await refresh();
  }
  let title = $state(null);

  let { api, t, scoped = false, monitorCapabilities, historyWindows, maxDesired = 2147483647 } = $props();
  let view = $state(untrack(() => scoped ? 'access' : 'groups'));
  let state = $state(null);
  let update = $state(null);
  let upgradeTarget = $state('');
  let upgradeStages = $state(null);
  let activeUpdate = $derived(update && !update.completed);
  let cluster = $state(null);
  let releases = $state({});
  let upgradeTargets = $state([]);
  let templates = $state([]);
  let subnets = $state([]);
  let subnetId = $state('');
  let configured = $state(false);
  let releaseId = $state('');
  let templateId = $state('');
  let desired = $state(1);
  let error = $state('');
  let refreshError = $state('');
  let busy = $state(false);
  let refreshing = $state(false);
  let canConfigure = $derived(configured && Object.keys(releases).length > 0 && (!scoped || subnets.length > 0));
  let canScale = $derived(group?.template_id && configured && !activeUpdate && !group.retiring);
  let availableReleases = $derived(Object.entries(releases).filter(([, release]) =>
    templates.some((template) => template.image === release.image)));
  let selectedSize = $derived(view === 'scale' ? group : selected);
  let group = $derived(view === 'create' ? null : state?.group);
  let ready = $derived(state?.nodes.filter((node) => workerStatus(node) === 'Ready').length ?? 0);
  let compatibleTemplates = $derived(templates.filter((template) => template.image === releases[releaseId]?.image));
  let selected = $derived(compatibleTemplates.find((template) => template.id === templateId));

  function selectDefaultTemplate() {
    templateId = (compatibleTemplates.find(({ vcpus, memory_mib }) => vcpus === 6 && memory_mib === 12288)
      || compatibleTemplates[0])?.id ?? '';
  }

  function workerStatus(node) {
    if (node.deletion_state === 'failed') return 'Deletion failed';
    if (node.deletion_state) return 'Deleting';
    if (node.status === 'succeeded') {
      if (group?.retiring) return 'Waiting for retirement';
      if (cluster?.reachable === false) return 'Kubernetes API unavailable';
      if (node.worker_node_uid) return node.worker_node_ready ? 'Ready' : 'Not ready';
      if (node.worker_node_error) return 'Kubernetes join blocked';
      return 'Waiting for Kubernetes';
    }
    return ({ queued: 'Queued', running: 'Provisioning', failed: 'Failed' })[node.status] ?? node.status;
  }

  const workers = $derived(state?.nodes ?? []);
  const workerStatuses = $derived([...new Set(workers.map(workerStatus))].sort());
  const filteredWorkers = $derived(workers.filter(node =>
    (!workerFilter || workerStatus(node) === workerFilter) &&
    [node.name, ...(!scoped ? [node.host] : [])].some(value =>
      value?.toLowerCase().includes(workerQuery.trim().toLowerCase()))));
  const pageCount = $derived(Math.max(1, Math.ceil(filteredWorkers.length / workerPageSize)));
  const page = $derived(Math.min(workerPage, pageCount - 1));
  const visibleWorkers = $derived(filteredWorkers.slice(page * workerPageSize, (page + 1) * workerPageSize));
  const metricsWorker = $derived(workers.find(node => node.id === monitoredNode && node.result?.id && !node.deletion_state));

  $effect(() => {
    if (workerPage !== page) workerPage = page;
    if (monitoredNode && !metricsWorker) monitoredNode = null;
  });

  async function toggleMetrics(node, trigger) {
    if (monitoredNode === node.id) {
      monitoredNode = null;
      return;
    }
    monitoredNode = node.id;
    metricsTrigger = trigger;
    await tick();
    metricsTitle?.focus();
  }

  async function closeMetrics() {
    monitoredNode = null;
    await tick();
    if (metricsTrigger?.isConnected) metricsTrigger.focus();
    else title?.focus();
  }

  async function open(next) {
    error = '';
    monitoredNode = null;
    workerQuery = '';
    workerFilter = '';
    workerPage = 0;
    if (next === 'create') {
      newName = '';
      releaseId = availableReleases[0]?.[0] ?? '';
      desired = 2;
      subnetId = '';
      selectDefaultTemplate();
    } else if (next === 'scale') {
      desired = group.desired_count + 1;
    } else if (next === 'update') {
      upgradeTarget = '';
      upgradeStages = null;
    }
    view = next;
    if (next === 'groups' && !state) void refresh();
    await tick();
    title?.focus();
  }

  async function refresh() {
    if (refreshing) return;
    refreshing = true;
    try {
      const [result, discovery, options, rollout, list, networks] = await Promise.all([
        api('/api/worker-group' + suffix), api('/api/worker-cluster'), api('/api/worker-templates'), api('/api/worker-group/rollout' + suffix), api('/api/worker-groups'), api('/api/instance-subnets').catch(() => null)
      ]);
      groups = list;
      if (networks) subnets = networks.filter((network) => network.vks_eligible);
      state = result.state;
      releases = result.releases;
      upgradeTargets = result.upgrade_targets ?? [];
      templates = options;
      cluster = discovery;
      configured = result.configured;
      update = rollout;
      if (view === 'overview' && !result.state.group && !list.some((entry) => entry.name === groupName)) {
        await open('groups');
      }
      refreshError = '';
    } catch (failure) {
      refreshError = failure.message;
    } finally {
      refreshing = false;
    }
  }

  onMount(() => {
    if (view !== 'access') void refresh();
    const timer = setInterval(() => { if (!busy && view !== 'access') void refresh(); }, 10000);
    return () => clearInterval(timer);
  });

  async function save(event) {
    event.preventDefault();
    const scaling = view === 'scale';
    if (busy || refreshing || !canConfigure || activeUpdate ||
        (scaling ? (!canScale || desired <= group.desired_count) : (newName === 'default' || group?.template_id || !selected || (scoped && !subnetId)))) return;
    error = '';
    busy = true;
    try {
      const query = scaling ? suffix : '?create=true&group=' + encodeURIComponent(newName);
      await api('/api/worker-group' + query, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          release_id: scaling ? group.release_id : releaseId,
          template_id: scaling ? group.template_id : selected.id,
          template_revision: scaling ? group.template_revision : selected.revision,
          desired_count: desired,
          subnet_id: (scaling ? group.subnet_id : subnetId) || undefined
        })
      });
      if (!scaling) groupName = newName;
      await refresh();
      await open('overview');
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
  async function deleteWorkers(allGroups = false) {
    if (busy || refreshing || (!allGroups && (!group || activeUpdate))) return;
    const message = allGroups
      ? t('Delete all VKS worker groups in this project? Their Kubernetes Nodes and VMs will be removed.')
      : t('Delete worker group {name} and clean up its Kubernetes Nodes and VMs?', { name: groupLabel });
    if (!window.confirm(message)) return;
    busy = true;
    error = '';
    try {
      await api(allGroups ? '/api/worker-cluster' : '/api/worker-group' + suffix, { method: 'DELETE' });
      await refresh();
      if (!allGroups && !state?.group) await open('groups');
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function previewUpgrade() {
    if (busy || !upgradeTarget) return;
    error = '';
    upgradeStages = null;
    busy = true;
    try {
      upgradeStages = await api(`/api/worker-group/upgrade-plan${suffix}&release_id=${encodeURIComponent(upgradeTarget)}`);
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function startUpgrade(event) {
    event.preventDefault();
    if (busy || refreshing || activeUpdate || !upgradeStages?.length || !upgradeTargets.includes(upgradeTarget)) return;
    busy = true;
    error = '';
    try {
      update = await api('/api/worker-group/rollout' + suffix, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ release_id: upgradeTarget }),
      });
      await open('overview');
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
  async function resumeUpgrade() {
    if (busy || !activeUpdate) return;
    busy = true;
    error = '';
    try {
      await api(`/api/worker-group/rollout/${update.id}/resume`, { method: 'POST' });
      await refresh();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>

<PageHeader>
  <h1 bind:this={title} tabindex="-1">{t({
    groups: pageTitles['worker-group'], access: scoped ? pageTitles['vks-access'] : 'kubectl', overview: 'Worker group', create: 'Create worker group', scale: 'Add workers', update: 'Update workers'
  }[view])}</h1>
  {#if view === 'groups'}
    <div class="action-list">
      <button class="secondary" onclick={() => open('access')}>kubectl</button>
      {#if groups.length}
        <button class="secondary" disabled={busy || refreshing} onclick={() => deleteWorkers(true)}>{t('Delete project VKS workers')}</button>
      {/if}
      <button class="primary" disabled={!canConfigure || !availableReleases.length || refreshing} onclick={() => open('create')}>{t('Create worker group')}</button>
    </div>
  {:else if view !== 'overview'}
    <button class="secondary" type="button" disabled={busy} onclick={() => open(['create','access'].includes(view) ? 'groups' : 'overview')}>{t(scoped && view === 'access' ? 'Worker groups' : 'Back to workers')}</button>
  {:else if state}
    <div class="action-list">
      <button class="secondary" onclick={() => open('groups')}>{t('Worker groups')}</button>
      <button class="secondary" type="button" disabled={refreshing || busy} onclick={refresh}>{t('Refresh')}</button>
      {#if group?.template_id && !group.retiring}
        {#if upgradeTargets.length || activeUpdate}
          <button class="secondary" type="button" disabled={!configured || busy} onclick={() => open('update')}>
            {t(activeUpdate ? 'Manage update' : 'Update workers')}
          </button>
        {/if}
        <button class="primary" type="button" disabled={!canScale || busy || group.desired_count >= maxDesired} onclick={() => open('scale')}>{t('Add workers')}</button>
      {:else if !group}
        <button class="primary" type="button" disabled={!canConfigure || !availableReleases.length || (group && !availableReleases.some(([id]) => id === group.release_id))} onclick={() => open('create')}>{t('Create worker group')}</button>
      {/if}
    </div>
  {/if}
</PageHeader>

{#if view !== 'access' && (error || refreshError)}<p class="error" role="alert">{t(error || refreshError)}</p>{/if}
{#if view === 'access'}
  <KubectlAccess {api} {t} endpoint={cluster?.endpoint} projectAccess={cluster?.project_access} vpcAccess={scoped} />
{:else if !state}
  {#if refreshError}
    <button class="secondary" type="button" disabled={refreshing} onclick={refresh}>{t('Refresh')}</button>
  {:else}
    <p class="muted" role="status">{t('Loading workers…')}</p>
  {/if}
{:else if view === 'groups'}
  <MetricStrip>
    {#if !scoped}
      <div><dt>NodePool</dt><dd>{cluster?.node_pool ?? '—'}</dd></div>
      <div><dt>{t('Control plane version')}</dt><dd>{cluster?.reachable ? cluster.version : t('Kubernetes API unavailable')}</dd></div>
    {/if}
    <div><dt>{t('Active worker groups')}</dt><dd>{activeGroups.length}</dd></div>
    <div><dt>{t('Worker groups being retired')}</dt><dd>{retiringGroups}</dd></div>
    <div><dt>{t('Workers ready')}</dt><dd>{cluster?.reachable ? (activeGroups.length ? sumMeasurements(activeGroups, 'ready') ?? '—' : 0) : '—'} / {activeGroups.length ? sumMeasurements(activeGroups, 'desired') ?? '—' : 0}</dd></div>
  </MetricStrip>
  <section class="panel">
    <div class="panel-heading"><h2>{t('Worker groups')}</h2><button class="secondary" disabled={refreshing} onclick={refresh}>{t('Refresh')}</button></div>
    {#each groups as entry (entry.id ?? entry.name)}
      {@const observed = cluster?.reachable && Number.isInteger(entry.ready)}
      {@const complete = observed && entry.desired > 0 && entry.ready === entry.desired}
      <button class="group-entry" disabled={refreshing} onclick={() => selectGroup(entry.name)}>
        <strong>{qualifiedName(entry)}</strong>
        <span>Kubernetes {releases[entry.release_id]?.kubernetes ?? entry.release_id}</span>
        <span>{entry.vcpus ?? '—'} vCPU · {entry.memory_mib ? entry.memory_mib / 1024 : '—'} GiB</span>
        <span class="pill status-pill" class:green={complete && !entry.retiring}
          class:failed={entry.cleanup_state === 'failed'}
          class:below={!entry.retiring && observed && entry.ready < entry.desired}>
          {#if entry.retiring}
            {t(cleanupLabels[entry.cleanup_state] ?? 'Waiting for retirement')}
          {:else if !Number.isInteger(entry.desired)}
            {t('Unverified')} {observed ? entry.ready : '—'} / —
          {:else if entry.desired === 0}
            {t('No workers requested')}
          {:else if !observed}
            {t('Unverified')} — / {entry.desired}
          {:else}
            {t(complete ? 'Ready' : entry.ready < entry.desired ? 'Below target' : 'Workers ready')} {entry.ready} / {entry.desired}
          {/if}
        </span>
        <span aria-hidden="true">›</span>
      </button>
    {:else}
      <p class="empty muted">{t(!configured ? 'Worker joining is not configured.' : !availableReleases.length ? 'No compatible worker templates are available.' : 'No worker instances yet.')}</p>
    {/each}
  </section>
{:else if view === 'create' || view === 'scale'}
  <form class="launch-layout" onsubmit={save}>
    <section class="panel">
      <div class="panel-heading"><h2>{t('Worker configuration')}</h2></div>
      <div class="create-form launch-form">
        {#if view === 'create'}
          <label>{t('Group name')}<input bind:value={newName} maxlength="63" pattern={'[a-z0-9](([a-z0-9]|-){0,61}[a-z0-9])?'} placeholder="web" required disabled={busy} /></label>
          {#if newName === 'default'}<p role="alert">{t('Choose a worker group name other than default.')}</p>
          {:else if groups.some(item => item.name === newName)}<p role="alert">{t('Group name already exists.')}</p>{/if}
          {#if subnets.length}
            <label>{t('Worker data network')}
              <select bind:value={subnetId} required={scoped} disabled={busy}>
                <option value="">{t(scoped ? 'Select' : 'Default VKS network')}</option>
                {#each subnets as subnet (subnet.id)}
                  <option value={subnet.id}>{subnet.name} · {subnet.prefix}</option>
                {/each}
              </select>
            </label>
          {/if}
          <label>{t('Worker release')}
            <select bind:value={releaseId} onchange={selectDefaultTemplate} required disabled={busy || Boolean(group)}>
              {#each availableReleases as [id, release] (id)}
                <option value={id}>{id} · {release.kubernetes}</option>
              {/each}
            </select>
          </label>
          <label>{t('VM template')}
            <select bind:value={templateId} required disabled={busy || !compatibleTemplates.length}>
              {#each compatibleTemplates as template (template.id)}
                <option value={template.id}>{t(template.name)} · {template.vcpus} vCPU · {template.memory_mib / 1024} GiB</option>
              {/each}
            </select>
          </label>
        {/if}
        {#if view === 'scale'}
          <p class="muted">{t('Current target')}: {group.desired_count}</p>
        {/if}
        <label class="worker-count">{t('Desired workers')}
          <input type="number" bind:value={desired} min={view === 'scale' ? group.desired_count + 1 : Math.max(1, group?.desired_count ?? 1)}
            max={maxDesired} step="1" required disabled={busy || activeUpdate} />
        </label>
        {#if activeUpdate}<p class="muted" role="status">{t('Update in progress')}</p>{/if}
      </div>
    </section>
    <section class="panel launch-summary">
      <div class="panel-heading"><h2>{t('Worker group')}</h2></div>
      <dl class="detail-list">
        {#if !scoped}
          <div><dt>NodePool</dt><dd>{cluster?.node_pool ?? '—'}</dd></div>
          <div><dt>{t('Placement')}</dt><dd>{t('Spread across hosts')}</dd></div>
        {/if}
        {#if selectedSize}
          <div><dt>{t('Size per worker')}</dt><dd><span class="resource-spec"><span>{selectedSize.vcpus} vCPU</span><span>{selectedSize.memory_mib / 1024} GiB</span></span></dd></div>
          <div><dt>{t('Storage')}</dt><dd><span class="resource-spec"><span>{t('Root disk')} {selectedSize.root_disk_gib} GiB</span><span>{t('Data disk')} {selectedSize.data_disk_gib} GiB</span></span></dd></div>
        {/if}
      </dl>
      <div class="summary-footer">
        <button class="primary" type="submit" disabled={busy || refreshing || !canConfigure || activeUpdate ||
          (view === 'scale' ? !canScale || !(desired > group.desired_count) : !newName || newName === 'default' || groups.some(item => item.name === newName) || !selected || (scoped && !subnetId))}>
          {t(busy ? 'Saving…' : view === 'scale' ? 'Add workers' : 'Create worker group')}
        </button>
      </div>
    </section>
  </form>
{:else if view === 'update'}
  {#if group?.template_id && configured}
    <section class="panel">
      <div class="panel-heading"><h2>{t('Worker release')}</h2></div>
      <form class="create-form launch-form" onsubmit={startUpgrade}>
        {#if activeUpdate}
          <p role="status">
            {t(update.completed ? 'Update completed' : 'Update in progress')}
            · {update.releases[Math.min(update.stage, update.releases.length - 1)]}
            · {Math.min(update.stage + 1, update.releases.length)} / {update.releases.length}
          </p>
          {#if update.message}<p class="muted">{t(update.message)}</p>{/if}
        {/if}
        {#if activeUpdate}
          <button type="button" class="secondary" disabled={busy} onclick={resumeUpgrade}>{t('Resume update')}</button>
        {:else if upgradeTargets.length}
          <div class="form-grid">
            <label>{t('Target release')}
              <select bind:value={upgradeTarget} onchange={() => { upgradeStages = null; }} disabled={busy} required>
                <option value="">{t('Select a release')}</option>
                {#each upgradeTargets as id (id)}
                  <option value={id}>{id} · {releases[id].kubernetes}</option>
                {/each}
              </select>
            </label>
          </div>
          {#if upgradeStages?.length}
            <div class="muted" aria-live="polite">
              <p>{upgradeStages.map((id) => releases[id]?.kubernetes ?? id).join(' → ')}</p>
              <p>{t('{count} workers to update', { count: group.desired_count })}</p>
              <p>{t('One replacement temporarily requires {cpu} vCPU, {memory} GiB RAM, {root} GiB root disk and {data} GiB data disk.', {
                cpu: group.vcpus, memory: group.memory_mib / 1024, root: group.root_disk_gib, data: group.data_disk_gib
              })}</p>
              <p>{t('Each stage waits for a compatible Kubernetes control plane version.')}</p>
            </div>
          {/if}
          <div class="form-footer">
            <button type="button" class="secondary" disabled={busy || !upgradeTarget} onclick={previewUpgrade}>{t('Preview update')}</button>
            <button type="submit" class="primary" disabled={busy || refreshing || !upgradeStages?.length || !upgradeTargets.includes(upgradeTarget)}>{t('Start update')}</button>
          </div>
        {:else}
          <p class="muted">{t('No updates are available for this worker group.')}</p>
        {/if}
      </form>
    </section>
  {/if}
{:else}
  <div class="panel-heading group-title">
    <h2>{groupLabel}</h2>
    {#if group}
      <button type="button" class="secondary" onclick={() => deleteWorkers()}
        disabled={busy || refreshing || !!activeUpdate || (group.retiring && !group.retirement_error && !failedDeletion)}>
        {t(group.retiring ? 'Retry worker cleanup' : 'Delete worker group')}
      </button>
    {/if}
  </div>
  {#if activeUpdate}
    <p class="muted">{t('Finish the worker update before deleting.')}</p>
  {:else if group?.retiring}
    {#if group.retirement_error || failedDeletion}
      <p class="error" role="status">{t('Worker cleanup failed')}{#if group.retirement_error || failedDeletion?.deletion_error} · {t(group.retirement_error ?? failedDeletion.deletion_error)}{/if}</p>
    {:else}
      <p role="status">{t(cleanupLabels[selectedGroup?.cleanup_state] ?? 'Waiting for retirement')}</p>
    {/if}
  {/if}
  {#if cluster?.configured}
    <MetricStrip>
      {#if !scoped}
        <div><dt>NodePool</dt><dd>{cluster.node_pool}</dd></div>
        <div><dt>{t('Control plane version')}</dt><dd>{cluster.reachable ? cluster.version : t('Kubernetes API unavailable')}</dd></div>
      {/if}
      {#if group}
        <div><dt>{t('Worker release')}</dt><dd>{releases[group.release_id]?.kubernetes ?? group.release_id}</dd></div>
        <div><dt>{t('Workers ready')}</dt><dd>{cluster.reachable ? ready : '—'} / {group.desired_count}</dd></div>
        <div><dt>{t('Worker data network')}</dt><dd>{group.subnet_id ? (subnets.find((subnet) => subnet.id === group.subnet_id)?.name ?? group.subnet_id) : t('Default VKS network')}</dd></div>
      {/if}
    </MetricStrip>
  {/if}
  {#if update && group?.template_id}
    {@const total = update.releases.length}
    <section class="panel worker-update">
      <div>
        <strong>{t(update.completed ? 'Update completed' : 'Update in progress')}</strong>
        {#if total}<small>{update.releases[Math.min(update.stage, total - 1)]} · {Math.min(update.stage + 1, total)} / {total}</small>{/if}
        {#if update.message}<p class="muted" role="status">{t(update.message)}</p>{/if}
      </div>
    </section>
  {/if}
  {#snippet workerList()}
  <section class="panel">
    <div class="panel-heading"><h2>{t('VKS worker VMs')}</h2></div>
    {#if workers.length}
      <div class="list-toolbar worker-controls">
        <label>{t('Search workers')}
          <input type="search" bind:value={workerQuery} oninput={() => { workerPage = 0; }} />
        </label>
        <label>{t('Status')}
          <select bind:value={workerFilter} onchange={() => { workerPage = 0; }}>
            <option value="">{t('All')}</option>
            {#each workerStatuses as status (status)}<option value={status}>{t(status)}</option>{/each}
            {#if workerFilter && !workerStatuses.includes(workerFilter)}
              <option value={workerFilter}>{t(workerFilter)}</option>
            {/if}
          </select>
        </label>
        <small>{filteredWorkers.length} / {workers.length}</small>
      </div>
      {#if filteredWorkers.length}
      <div class="table-scroll">
        <!-- svelte-ignore a11y_no_redundant_roles (Keep table semantics in the mobile layout.) -->
        <table class="worker-table" role="table">
          <thead><tr>
            <th scope="col" role="columnheader">{t('Virtual machine')}</th>{#if !scoped}<th scope="col" role="columnheader">{t('Node')}</th>{/if}<th scope="col" role="columnheader">{t('Worker release')}</th>
            <th scope="col" role="columnheader">{t('Size')}</th><th scope="col" role="columnheader">{t('Status')}</th><th scope="col" role="columnheader">{t('Actions')}</th>
          </tr></thead>
          <!-- svelte-ignore a11y_no_redundant_roles -->
          <tbody role="rowgroup">
            {#each visibleWorkers as node (node.id)}
              {@const status = workerStatus(node)}
              <!-- svelte-ignore a11y_no_redundant_roles -->
              <tr class="worker-row" role="row">
                <td class="worker-name" role="cell"><strong>{node.name}</strong></td>
                {#if !scoped}<td class="worker-host" role="cell"><span class="mobile-label">{t('Node')} </span>{node.host === 'auto' ? t('Automatic placement') : node.host}</td>{/if}
                <td class="worker-release" role="cell"><span class="mobile-label">{t('Worker release')} </span>{releases[node.worker_release_id]?.kubernetes ?? node.worker_release_id}</td>
                <td class="worker-size" role="cell"><span class="resource-spec"><span>{node.vcpus} vCPU</span><span>{node.memory_mib / 1024} GiB</span></span><small><span class="resource-spec"><span>{t('Root disk')} {node.root_disk_gib} GiB</span><span>{t('Data disk')} {node.data_disk_gib} GiB</span></span></small></td>
                <td class="worker-status" role="cell">
                  <span class="pill status-pill" class:green={status === 'Ready'} class:failed={['Failed', 'Deletion failed', 'Not ready', 'Kubernetes join blocked'].includes(status)}>{t(status)}</span>
                  {#if node.deletion_error || node.error || node.worker_node_error}
                    <small class="job-error">{t(node.deletion_error ?? node.error ?? node.worker_node_error)}</small>
                  {/if}
                </td>
                <td class="worker-actions" role="cell">
                  {#if node.result?.id && !node.deletion_state}
                    <button type="button" class="secondary" aria-expanded={monitoredNode === node.id}
                      onclick={event => toggleMetrics(node, event.currentTarget)}>{t('Instance metrics')}</button>
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <div class="worker-pagination">
        <ListPagination {t} size={workerPageSize} sizes={[10, 25, 50, 100]}
          resize={size => { workerPageSize = size; workerPage = 0; }}
          first={page * workerPageSize + 1} last={Math.min((page + 1) * workerPageSize, filteredWorkers.length)}
          total={filteredWorkers.length}
          previous={page > 0 ? () => { workerPage = page - 1; } : undefined}
          next={page + 1 < pageCount ? () => { workerPage = page + 1; } : undefined} />
      </div>
      {:else}<p class="empty muted">{t('No matching resources')}</p>{/if}
    {:else}
      <div class="empty-list">
        <p>{t('No worker instances yet.')}</p>
        {#if !cluster?.configured}
          <p>{t('Connect a Kubernetes cluster to manage worker groups.')}</p>
        {:else if !configured}
          <p>{t('Worker joining is not configured.')}</p>
        {:else if !Object.keys(releases).length}
          <p>{t('No Kubernetes worker releases published.')}</p>
        {:else if !availableReleases.length}
          <p>{t('No compatible worker templates are available.')}</p>
        {/if}
      </div>
    {/if}
  </section>
  {/snippet}
  {#snippet workerDetail()}
  {#if metricsWorker}
    <section class="panel" aria-labelledby="worker-metrics-title">
      <div class="panel-heading">
        <div>
          <h2 id="worker-metrics-title" bind:this={metricsTitle} tabindex="-1">{t('Instance metrics')}</h2>
          <p class="muted">{metricsWorker.name}</p>
        </div>
        <button type="button" class="secondary" onclick={closeMetrics}>{t('Close')}</button>
      </div>
      {#key metricsWorker.id}
        <InstanceMetrics {monitorCapabilities} windows={historyWindows} id={metricsWorker.id} {api} {t} showHeading={false} />
      {/key}
    </section>
  {/if}
  {/snippet}
  <ResourceInspector list={workerList} close={closeMetrics} detail={metricsWorker ? workerDetail : undefined} />
{/if}

<style>
  .group-title { margin-bottom: .7rem; }
  .group-entry { display: grid; align-items: center; text-align: left; grid-template-columns: 1.2fr 1fr 1fr auto auto; gap: 1rem; padding: 1.2rem; width: 100%; border: 0; border-radius: 0; border-bottom: 1px solid var(--line); white-space: normal; font-weight: 500; }
  .group-entry .below { color: #804400; background: #fff2d9; }
  .group-entry .pill { white-space: normal; justify-self: start; }
  .group-entry:hover { background: #f5fbf7; }
  .group-entry strong { color: var(--accent); font-size: 1rem; overflow-wrap: anywhere; }
  @media(max-width: 850px) {
    .group-entry { grid-template-columns: 1fr auto; gap: .6rem; }
    .group-entry span:last-child { display: none; }
  }
  @media(max-width: 480px) {
    .group-entry { grid-template-columns: minmax(0,1fr); gap: .35rem; padding: 1rem; }
  }
  h1:focus { outline: none; }
  .worker-update { padding: .75rem 1rem; }
  .worker-update small { display: block; }
  .worker-count { max-width: 11rem; }
  .worker-controls { align-items: end; }
  .worker-host { white-space: nowrap; }
  .worker-name strong { word-break: break-all; }
  .worker-actions button[aria-expanded=true] { border-color: var(--accent); color: var(--accent); }
  .worker-name { min-width: 10rem; overflow-wrap: anywhere; }
  .mobile-label { display: none; }

  @media (max-width: 800px) {
    .worker-table, .worker-table tbody { display: block; }
    .worker-table thead {
      position: absolute;
      width: 1px;
      height: 1px;
      overflow: hidden;
      clip-path: inset(50%);
      white-space: nowrap;
    }
    .worker-row {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: .45rem .65rem;
      padding: .85rem 1rem;
      border-bottom: 1px solid var(--line);
    }
    .worker-row:last-child { border-bottom: 0; }
    .worker-row td { min-width: 0; padding: 0; border: 0; }
    .worker-name, .worker-size, .worker-actions { grid-column: 1 / -1; }
    .worker-host { grid-column: 1; white-space: normal; }
    .worker-release { grid-column: 2; }
    .worker-status { grid-column: 1 / -1; grid-row: 2; }
    .worker-actions:empty { display: none; }
    .mobile-label { display: block; color: var(--muted); font-size: .75rem; }
  }
</style>
