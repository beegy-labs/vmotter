<script>
  import { createFleetEventReader } from "../../shared/observability/monitor-client.js";
  import ListPagination from '../../shared/ui/ListPagination.svelte';
  import ResourceInspector from '../../shared/ui/ResourceInspector.svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { previousPageOffset, observationLabels, observationOptions } from "../../shared/observability/observation.js";
  import WorkerGroupCapacityTable from "../../shared/ui/WorkerGroupCapacityTable.svelte";
  import SiteInventory from './SiteInventory.svelte';
  import { formatBytes, formatMetricNumber, formatNullableNumber as number } from '../../shared/format/format-metrics.js';
  import { nodeRoles } from '../../shared/observability/node-roles.js';
  import { onMount, tick } from 'svelte';

  let { api, t, openCluster, openHosts, openNetwork, openEvents } = $props();
  const readFleetEvents = createFleetEventReader(api);
  const views = ['summary', 'clusters', 'nodes', 'pods'];
  const states = {
    disabled: 'Kubernetes is not configured.',
    collecting: 'Waiting for the first Kubernetes report.',
    failed: 'Kubernetes collection failed.',
    stale: 'Kubernetes data is stale.',
  };
  function locationState() {
    const params = new URLSearchParams(window.location.search);
    const view = params.get('view');
    const size = Number(params.get('limit'));
    const offset = Number(params.get('offset'));
    return { pageSize: [25, 50, 100].includes(size) ? size : 25,
      offset: Number.isSafeInteger(offset) && offset > 0 ? offset : 0,
      pod: view === 'pods' ? params.get('pod') || '' : '',
      view: views.includes(view) ? view : 'summary', status: params.get('status') || 'all', query: params.get('q') || '', cluster: params.get('cluster') || '', region: params.get('region') || '', workload: params.get('workload') || '',
      detailCluster: view === 'nodes' ? params.get('nodeCluster') || '' : '',
      node: params.get('node') || '', worker: view === 'nodes' ? params.get('worker') || '' : '', layout: params.get('layout') === 'grid' ? 'grid' : 'table' };
  }
  const initial = locationState();
  let view = $state(initial.view);
  let status = $state(initial.status);
  let query = $state(initial.query);
  let cluster = $state(initial.cluster);
  let region = $state(initial.region);
  let workload = $state(initial.workload);
  let detailCluster = $state(initial.detailCluster);
  let node = $state(initial.node);
  let layout = $state(initial.layout);
  let worker = $state(initial.worker);
  let detail = $state(null);
  let detailError = $state('');
  let detailRequest;
  let nodeButton;
  let detailTitle = $state();
  let clusters = $state([]);
  let regions = $state([]);
  let regionOptions = $derived([...regions].sort((a, b) => (a.name ?? '').localeCompare(b.name ?? '')));
  let shownRegions = $derived(region ? regions.filter(row => row.id === region) : regions);
  let summary = $state(null);
  let recentEvents = $state(null);
  let eventError = $state('');
  let eventRequest;
  let listing = $state(null);
  let offset = $state(initial.offset);
  let pageSize = $state(initial.pageSize);
  let podSelection = $state(initial.pod);
  let selectedPod = $derived(listing?.rows.find(row => podKey(row) === podSelection));
  let podTrigger;
  let podTitle = $state();
  let listSearch = $state();

  function podKey(row) {
    return JSON.stringify([row.cluster, row.namespace, row.name, row.uid ?? null]);
  }

  let busy = $state(false);
  let summaryError = $state('');
  let listError = $state('');
  let listRequest;
  let summaryRequest;
  let filterTimer;
  let restorePosition;
  let statuses = $derived(view === 'clusters' ? ['all', 'failed', 'stale', 'collecting', 'current']
    : view === 'pods' ? ['all', 'ready', 'not-ready', 'running', 'pending'] : ['all', 'ready', 'not-ready', 'current-not-ready']);
  const labels = { all: 'All', ready: 'Ready', 'not-ready': 'Not ready', 'current-not-ready': 'Not ready in current reports', running: 'Running', pending: 'Pending', ...observationLabels };

  function savePosition() {
    const focused = document.activeElement?.dataset?.fleetFocus;
    history.replaceState({
      ...history.state,
      fleetPosition: { focus: focused, scroll: window.scrollY, offset },
    }, '', window.location.href);
  }

  async function restorePositionAfterRender() {
    if (!restorePosition) return;
    const position = restorePosition;
    if (position.focus === 'node-pods' && !detail && !detailError) return;
    restorePosition = null;
    await tick();
    if (position.focus) {
      const trigger = [...document.querySelectorAll('[data-fleet-focus]')]
        .find(item => item.dataset.fleetFocus === position.focus);
      trigger?.focus({ preventScroll: true });
    }
    if (Number.isFinite(position.scroll)) window.scrollTo({ top: position.scroll, behavior: 'instant' });
  }

  function remember(push = false) {
    const url = new URL(window.location.href);
    url.searchParams.set('area', 'monitor');
    url.searchParams.set('view', view);
    if (view !== 'summary' && offset) url.searchParams.set('offset', offset);
    else url.searchParams.delete('offset');
    if (view !== 'summary' && pageSize !== 25) url.searchParams.set('limit', pageSize);
    else url.searchParams.delete('limit');
    if (view === 'pods' && podSelection) url.searchParams.set('pod', podSelection);
    else url.searchParams.delete('pod');
    if (view === 'nodes' && worker) url.searchParams.set('worker', worker);
    else url.searchParams.delete('worker');
    if (view === 'nodes' && layout === 'grid') url.searchParams.set('layout', layout);
    else url.searchParams.delete('layout');
    if (node && view !== 'summary') url.searchParams.set('node', node);
    else url.searchParams.delete('node');
    if (detailCluster && view === 'nodes') url.searchParams.set('nodeCluster', detailCluster);
    else url.searchParams.delete('nodeCluster');
    if (cluster) url.searchParams.set('cluster', cluster);
    else url.searchParams.delete('cluster');
    if (region) url.searchParams.set('region', region);
    else url.searchParams.delete('region');
    if (workload && view === 'pods') url.searchParams.set('workload', workload);
    else url.searchParams.delete('workload');
    if (status === 'all') url.searchParams.delete('status');
    else url.searchParams.set('status', status);
    if (query.trim()) url.searchParams.set('q', query.trim());
    else url.searchParams.delete('q');
    if (push && url.href !== window.location.href) {
      const state = { ...history.state };
      delete state.fleetPosition;
      history.pushState(state, '', url);
    }
    else history.replaceState(history.state, '', url);
  }

  async function refreshRecentEvents() {
    if (!openEvents || view !== 'summary') return;
    eventRequest?.abort();
    const request = new AbortController();
    eventRequest = request;
    const params = new URLSearchParams({recent:'true'});
    if (region) params.set('region', region);
    try {
      const report = await readFleetEvents(params, observationOptions(request.signal));
      if (request.signal.aborted) return;
      recentEvents = report.rows;
      eventError = '';
    } catch (failure) {
      if (!request.signal.aborted) eventError = failure.message;
    }
  }

  async function refreshSummary() {
    if (summaryRequest) return;
    void refreshRecentEvents();
    const request = new AbortController();
    summaryRequest = request;
    try {
      const params = new URLSearchParams();
      if (cluster) params.set('cluster', cluster);
      if (region) params.set('region', region);
      const report = await api('/api/monitor/summary?' + params, observationOptions(request.signal));
      if (request.signal.aborted) return;
      summary = report;
      regions = report.regions ?? [];
      clusters = report.clusters ?? [];
      summaryError = '';
      if (view === 'summary') void restorePositionAfterRender();
    } catch (failure) {
      if (!request.signal.aborted) summaryError = failure.message;
    } finally {
      if (summaryRequest === request) summaryRequest = null;
    }
  }

  async function loadList(next = offset, retry = true, pinRevision = true) {
    listRequest?.abort();
    if (view === 'summary') return;
    const request = new AbortController();
    listRequest = request;
    busy = true;
    listError = '';
    const params = new URLSearchParams({ status, q: query.trim(), offset: next, limit: pageSize });
    if (cluster) params.set('cluster', cluster);
    if (region) params.set('region', region);
    if (worker && view === 'nodes') params.set('worker', worker);
    if (node && view === 'pods') params.set('node', node);
    if (workload && view === 'pods') params.set('workload', workload);
    if (pinRevision && next && listing?.revision != null) params.set('revision', listing.revision);
    try {
      const result = await api('/api/monitor/' + view + '?' + params, observationOptions(request.signal));
      if (request.signal.aborted) return;
      if (next > 0 && !result.rows.length) return loadList(0, false);
      listing = result;
      offset = next;
      remember();
      void restorePositionAfterRender();
    } catch (failure) {
      if (request.signal.aborted) return;
      if (failure.status === 409 && retry) return loadList(0, false);
      if ([401, 403].includes(failure.status)) {
        listing = null;
        podSelection = '';
      }
      listError = failure.message;
    } finally {
      if (listRequest === request) busy = false;
    }
  }

  async function loadDetail(focus = false) {
    detailRequest?.abort();
    if (view !== 'nodes' || !detailCluster || !node) return;
    const request = new AbortController();
    detailRequest = request;
    detailError = '';
    try {
      const path = '/api/monitor/nodes/' + encodeURIComponent(detailCluster) + '/' + encodeURIComponent(node);
      const response = await api(path + (region ? '?region=' + encodeURIComponent(region) : ''),
        observationOptions(request.signal));
      if (!request.signal.aborted) detail = response;
    } catch (failure) {
      if (!request.signal.aborted) {
        if ([401, 403, 404].includes(failure.status)) detail = null;
        detailError = failure.message;
      }
    } finally {
      if (detailRequest === request) detailRequest = null;
    }
    if (!request.signal.aborted) {
      if (focus) {
        await tick();
        detailTitle?.focus();
      } else if (restorePosition?.focus === 'node-pods') {
        void restorePositionAfterRender();
      }
    }
  }

  function openNode(row, event, save = true) {
    if (save) savePosition();
    nodeButton = event.currentTarget;
    node = row.name;
    detailCluster = row.cluster;
    detail = null;
    remember(true);
    void loadDetail(true);
  }

  function showClusterNodes(id) {
    if (cluster !== id) clearSummary();
    cluster = id;
    select('nodes');
    void refreshSummary();
  }

  function openAssignedNode(row, event) {
    savePosition();
    clearTimeout(filterTimer);
    filterTimer = undefined;
    if (cluster !== row.cluster) clearSummary();
    cluster = row.cluster;
    podSelection = '';
    view = 'nodes';
    worker = '';
    query = '';
    status = 'all';
    workload = '';
    listing = null;
    offset = 0;
    openNode({ cluster: row.cluster, name: row.node }, event, false);
    void refreshSummary();
    void loadList();
  }

  function showNodePods() {
    if (cluster !== detailCluster) clearSummary();
    cluster = detailCluster;
    select('pods', 'all', '', node);
    summaryRequest?.abort();
    summaryRequest = null;
    void refreshSummary();
  }

  async function closeNode() {
    detailRequest?.abort();
    node = '';
    detailCluster = '';
    detail = null;
    remember();
    await tick();
    (nodeButton?.isConnected ? nodeButton : listSearch)?.focus();
  }

  async function openPod(row, trigger) {
    podTrigger = trigger;
    podSelection = podKey(row);
    remember();
    await tick();
    podTitle?.focus();
  }

  async function closePod() {
    podSelection = '';
    remember();
    await tick();
    (podTrigger?.isConnected ? podTrigger : listSearch)?.focus();
  }

  function select(next, nextStatus = 'all', nextWorkload = '', nextNode = '', nextWorker = '') {
    savePosition();
    restorePosition = null;
    clearTimeout(filterTimer);
    filterTimer = undefined;
    detailRequest?.abort();
    detail = null;
    detailCluster = '';
    podSelection = '';
    node = nextNode;
    worker = nextWorker;
    view = next;
    status = nextStatus;
    workload = nextWorkload;
    query = '';
    listing = null;
    offset = 0;
    remember(true);
    void loadList();
    if (next === 'summary') void refreshRecentEvents();
  }

  function filter() {
    offset = 0;
    podSelection = '';
    if (view === 'nodes' && detailCluster) {
      detailRequest?.abort();
      detailCluster = '';
      detail = null;
      node = '';
    }
    listRequest?.abort();
    remember();
    clearTimeout(filterTimer);
    filterTimer = undefined;
    filterTimer = setTimeout(() => { filterTimer = undefined; void loadList(); }, 200);
  }

  function showRegion(id) {
    region = id;
    changeScope();
  }

  function clearSummary() {
    summaryRequest?.abort();
    summaryRequest = null;
    summary = null;
    recentEvents = null;
    eventError = '';
    eventRequest?.abort();
    summaryError = '';
  }

  function changeScope() {
    clearTimeout(filterTimer);
    filterTimer = undefined;
    savePosition();
    restorePosition = null;
    detailRequest?.abort();
    detail = null;
    detailCluster = '';
    node = '';
    podSelection = '';
    worker = '';
    clearSummary();
    listing = null;
    offset = 0;
    remember(true);
    refresh();
  }

  function refresh() {
    void refreshSummary();
    void loadList();
    void loadDetail();
  }

  function restore(event) {
    restorePosition = event.state?.fleetPosition;
    const next = locationState();
    const changedScope = next.cluster !== cluster || next.region !== region;
    clearTimeout(filterTimer);
    filterTimer = undefined;
    detailRequest?.abort();
    view = next.view;
    status = statuses.includes(next.status) ? next.status : 'all';
    query = next.query;
    cluster = next.cluster;
    region = next.region;
    workload = next.workload;
    detailCluster = next.detailCluster;
    node = next.node;
    worker = next.worker;
    layout = next.layout;
    detail = null;
    listing = null;
    offset = next.offset || restorePosition?.offset || 0;
    pageSize = next.pageSize;
    podSelection = next.pod;
    if (changedScope) clearSummary();
    refresh();
  }

  onMount(() => {
    if (!statuses.includes(status)) status = 'all';
    restorePosition = history.state?.fleetPosition;
    remember();
    refresh();
    const timer = setInterval(() => {
      void refreshSummary();
      if (view !== 'summary' && !busy && !filterTimer) void loadList(offset, true, false);
      if (!detailRequest) void loadDetail();
    }, 10000);
    window.addEventListener('popstate', restore);
    return () => {
      clearInterval(timer);
      clearTimeout(filterTimer);
    filterTimer = undefined;
      listRequest?.abort();
      summaryRequest?.abort();
      detailRequest?.abort();
      eventRequest?.abort();
      window.removeEventListener('popstate', restore);
    };
  });
</script>

<PageHeader>
  <div>
    <h1>{t('Kubernetes diagnostics')}</h1>
    {#if summary?.observed_at}
      <p class="muted">{t('Oldest Kubernetes snapshot')} · {new Date(summary.observed_at * 1000).toLocaleString(undefined, { timeZoneName: 'short' })}</p>
    {/if}
  </div>
  <div class="fleet-tabs">
    {#if region || regionOptions.length > 1}
      <select aria-label={t('Region')} bind:value={region} onchange={changeScope}>
        <option value="">{t('All regions')}</option>
        {#if region && !regionOptions.some(item => item.id === region)}
          <option value={region}>{region}</option>
        {/if}
        {#each regionOptions as item (item.id)}<option value={item.id}>{item.name ?? t('Unassigned region')}</option>{/each}
      </select>
    {:else if regionOptions.length}
      <span class="muted">{regionOptions[0].name ?? t('Unassigned region')}</span>
    {/if}
    {#if clusters.length > 1}
      <select aria-label={t('Cluster')} bind:value={cluster} onchange={changeScope}>
        <option value="">{t('All clusters')}</option>
        {#each clusters as id (id)}<option value={id}>{id}</option>{/each}
      </select>
    {/if}
    <button class="secondary" type="button" onclick={refresh} disabled={busy}>{t('Refresh')}</button>
  </div>
</PageHeader>

{#if summaryError}<p role="alert" class="error">{t(summaryError)}</p>{/if}
{#if summary && states[summary.cluster_state]}
  <p class="muted" role="status">{t(states[summary.cluster_state])}</p>
{/if}

{#if view !== 'summary'}
<div class="fleet-tabs" aria-label={t('Fleet views')}>
  <button class="secondary" type="button" aria-pressed={view === 'summary'} onclick={() => select('summary')}>{t('Overview')}</button>
  <button class="secondary" type="button" aria-pressed={view === 'clusters'} onclick={() => select('clusters')}>{t('Clusters')}</button>
  <button class="secondary" type="button" aria-pressed={view === 'nodes'} onclick={() => select('nodes')}>{t('Nodes')}</button>
  <button class="secondary" type="button" aria-pressed={view === 'pods'} onclick={() => select('pods')}>{t('Pods')}</button>
</div>
{/if}

{#if view === 'summary'}
  {#if summary}
    {#snippet networkMetric(label, value, registered)}
      <span>{t(label)}</span><strong>{number(value)}</strong><small>{t('Registered')} · {number(registered)}</small>
    {/snippet}
    <div class="fleet-metrics">
      <button class="secondary" onclick={() => openHosts(region)}><span>{t('Nodes')}</span><strong>{number(summary.reachable_hosts)} / {number(summary.configured_hosts)}</strong><small>{t('KVM hosts responding / configured')}</small></button>
      {#if openNetwork}
        <button class="secondary" onclick={() => openHosts(region)}>{@render networkMetric('Regions with responding hosts', summary.active_regions, summary.registration?.regions)}</button>
      {:else}
        <div class="fleet-static-metric">{@render networkMetric('Regions with responding hosts', summary.active_regions, summary.registration?.regions)}</div>
      {/if}
      <button class="secondary" data-fleet-focus="cluster-list" onclick={() => select('clusters')}><span>{t('Configured clusters')}</span><strong>{number(summary.configured_clusters)}</strong></button>
      {#if openNetwork}
        <button class="secondary" onclick={() => openNetwork(cluster, region)}>{@render networkMetric('VPCs with verified NICs', summary.connected_vpcs, summary.registration?.vpcs)}</button>
      {:else}
        <div class="fleet-static-metric">{@render networkMetric('VPCs with verified NICs', summary.connected_vpcs, summary.registration?.vpcs)}</div>
      {/if}
      <div class="fleet-static-metric"><span>{t('Zones')}</span><strong>{number(summary.registration?.zones)}</strong></div>
    </div>
    <SiteInventory inventory={summary.site_inventory} {t} {region} {openHosts} />
    <section class="panel">
      <div class="panel-heading"><h2>{t('Edge traffic · latest report')}</h2></div>
      {#if summary.edge_bytes_global}
        {@const sample = summary.edge_bytes_global}
        <div class="fleet-details">
          {#if sample.host}<strong>{sample.host}</strong>{/if}
          <span>{t('Received')} (RX) <strong>{formatBytes(sample.rx)}</strong> · {formatBytes(sample.rx / sample.seconds)}/s</span>
          <span>{t('Sent')} (TX) <strong>{formatBytes(sample.tx)}</strong> · {formatBytes(sample.tx / sample.seconds)}/s</span>
          <small>{t('Last report from this Edge host. Bytes and average rates include IPv4 headers.')}</small>
          <small>{formatMetricNumber(sample.seconds)} s · {new Date(sample.reported_at * 1000).toLocaleString()}</small>
        </div>
      {:else}
        <p class="muted">{t('No valid Edge sample in the last 90 seconds.')}</p>
      {/if}
    </section>
    {#if summary.managed_vks}
      {@const service = summary.vks_global}
      <section class="panel">
        <div class="panel-heading"><h2>VKS · {t('All regions')}</h2>
          <span>{t('Worker groups')} · {number(service?.groups.length)}</span>
        </div>
        <div class="fleet-details">
          <span>{t('Ready masters / total')} <strong>{number(service?.masters?.ready)} / {number(service?.masters?.total)}</strong></span>
        </div>
        <WorkerGroupCapacityTable groups={service?.groups} {t} />
      </section>
    {/if}
    {#if summary.host_issues?.length || summary.network_observation?.mismatched_ports || summary.network_observation?.stale_ports
      || summary.network_observation?.inactive_ports || summary.network_observation?.missing_ports || summary.host_health?.collecting
      || summary.current_not_ready_nodes || summary.cluster_health?.failed || summary.cluster_health?.stale || summary.cluster_health?.collecting}
      <section class="panel">
        <div class="panel-heading"><h2>{t('Needs attention')}</h2></div>
        <div class="fleet-details">
          {#each [['failed','Host collection failed'],['stale','Host observation delayed'],['collecting','Hosts awaiting observation']] as [key,label] (key)}
            {#if summary.host_health?.[key]}<button class="secondary" type="button" onclick={() => openHosts(region,key)}>{t(label)} · {number(summary.host_health[key])}</button>{/if}
          {/each}
          {#each ['failed', 'stale', 'collecting'] as health (health)}
            {#if summary.cluster_health?.[health]}
              <button type="button" class="secondary" onclick={() => select('clusters', health)}>
                {t(observationLabels[health])} · {number(summary.cluster_health[health])}
              </button>
            {/if}
          {/each}
          {#if summary.current_not_ready_nodes}
            <button class="secondary" type="button" onclick={() => select('nodes','current-not-ready')}>{t('Not ready')} · {number(summary.current_not_ready_nodes)}</button>
          {/if}
          {#each [['mismatched_ports','mismatch','NIC or zone mismatch'],['stale_ports','stale','NIC observation delayed'],
            ['inactive_ports','inactive','Link inactive'],['missing_ports','missing','VM missing']] as [key, state, label] (key)}
            {#if summary.network_observation?.[key] && openNetwork}
              <button class="secondary" type="button" onclick={() => openNetwork(cluster,region,state)}>{t(label)} · {number(summary.network_observation[key])}</button>
            {/if}
          {/each}
        </div>
        {#if summary.host_issues?.length}
          <ul class="host-observation-issues">
            {#each summary.host_issues as host (host.name)}
              <li>
                {#if host.host_id}<button class="text-button" type="button" onclick={() => openHosts(region,host.state,host.host_id)}>{host.name}</button>
                {:else}<strong>{host.name}</strong>{/if}
                <span>{t(host.state === 'failed' ? 'Host collection failed' : 'Host observation delayed')}</span>
                {#if host.linked_nodes}
                  <button type="button" class="secondary" onclick={() => select('nodes','all','','',host.name)}>{t('Linked nodes')} · {number(host.linked_nodes)}</button>
                  {#if host.not_ready_nodes}
                    <button type="button" class="secondary" onclick={() => select('nodes','current-not-ready','','',host.name)}>{t('Not ready in current reports')} · {number(host.not_ready_nodes)}</button>
                  {/if}
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>
    {/if}
    {#if shownRegions.length}
      <section class="panel">
        <div class="panel-heading"><h2>{t('Regions')}</h2></div>
        <div class="table-scroll">
          <table class="admin-table" role={'table'}>
            <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Region')}</th><th role={'columnheader'} scope="col">{t('Nodes')}</th><th role={'columnheader'} scope="col">{t('Ready nodes')}</th><th role={'columnheader'} scope="col">{t('Running pods')}</th><th role={'columnheader'} scope="col">{t('Last successful observation')}</th></tr></thead>
            <tbody role={'rowgroup'}>
              {#each shownRegions as item (item.id)}
                <tr role={'row'}>
                  <th role={'rowheader'} scope="row"><button type="button" class="text-button" onclick={() => showRegion(item.id)}>{item.name ?? t('Unassigned region')}</button></th>
                  <td role={'cell'} data-label={t('Nodes')}>{number(item.reachable_hosts)} / {number(item.configured_hosts)}</td>
                  <td role={'cell'} data-label={t('Ready nodes')}>{summary.counts ? number(item.ready_nodes) + ' / ' + number(item.nodes) : '—'}</td>
                  <td role={'cell'} data-label={t('Running pods')}>{summary.counts ? number(item.running_pods) : '—'}</td>
                  <td role={'cell'} data-label={t('Last successful observation')}>{item.latest_host_observation ? new Date(item.latest_host_observation * 1000).toLocaleString() : '—'}</td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
      </section>
    {/if}
    {#if openEvents}
      <section class="panel">
        <div class="panel-heading">
          <h2>{t('Recent host changes')}</h2>
          <button type="button" class="secondary" onclick={() => openEvents(region)}>{t('View events')}</button>
        </div>
        {#if eventError}<p class="fleet-details error" role="alert">{t(eventError)}</p>{/if}
        {#if recentEvents?.length}
          <div class="table-scroll">
            <table class="admin-table" role={'table'}>
              <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Node')}</th><th role={'columnheader'} scope="col">{t('Event')}</th><th role={'columnheader'} scope="col">{t('Location')}</th><th role={'columnheader'} scope="col">{t('Source')}</th><th role={'columnheader'} scope="col">{t('Result')}</th><th role={'columnheader'} scope="col">{t('Time')}</th></tr></thead>
              <tbody role={'rowgroup'}>
                {#each recentEvents as row (row.id)}
                  <tr role={'row'}>
                    <th role={'rowheader'} scope="row"><button type="button" class="text-button" onclick={() => openEvents(region, row.id)}>{row.worker_name}</button></th>
                    <td role={'cell'} data-label={t('Event')}>{t(row.action === 'registered' ? 'Registered' : 'Updated')}</td>
                    <td role={'cell'} data-label={t('Location')}>{[row.region,row.zone,row.site].filter(Boolean).join(' / ') || '—'}</td>
                    <td role={'cell'} data-label={t('Source')}>{t(row.source)} · {row.actor}</td>
                    <td role={'cell'} data-label={t('Result')}>{t(row.result === 'applied' ? 'Applied' : 'Unknown')}</td>
                    <td role={'cell'} data-label={t('Time')}>{new Date(row.recorded_at).toLocaleString()}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {:else if recentEvents}<p class="fleet-details">{t('No matching resources')}</p>
        {:else if !eventError}<p class="fleet-details" role="status">{t('Loading…')}</p>{/if}
      </section>
    {/if}
    <details>
      <summary>{t('Kubernetes diagnostics')}</summary>
      <div class="fleet-details">
      <button class="secondary" data-fleet-focus="ready-nodes" onclick={() => select('nodes', 'ready')}><span>{t('Ready nodes')}</span><strong>{number(summary.counts?.ready_nodes)} / {number(summary.counts?.nodes)}</strong></button>
      <button class="secondary" data-fleet-focus="running-pods" onclick={() => select('pods', 'running')}><span>{t('Running pods')}</span><strong>{number(summary.counts?.running_pods)}</strong></button>
        <button class="secondary" onclick={() => select('pods','pending')}>{t('Pending pods')} · {number(summary.counts?.pending_pods)}</button>
      </div>
    {#if summary.counts?.workloads && Object.keys(summary.counts.workloads).length}
      <section class="panel">
        <div class="panel-heading"><h2>{t('Running pods by workload')}</h2></div>
        <div class="fleet-details">
          {#each Object.entries(summary.counts.workloads) as [kind, count] (kind)}
            <button type="button" class="secondary" onclick={() => select('pods', 'running', kind)}>{t(kind)} · {number(count)}</button>
          {/each}
        </div>
      </section>
    {/if}
    </details>
  {:else if !summaryError}
    <p role="status">{t('Loading…')}</p>
  {/if}
{:else}
  {#snippet inspectorDetail()}
  {#if view === 'pods'}
    <section class="panel">
      <div class="panel-heading">
        <h2 bind:this={podTitle} tabindex="-1">{selectedPod?.name ?? t('Pod details')}</h2>
        <button class="secondary" type="button" onclick={closePod}>{t('Close')}</button>
      </div>
      {#if selectedPod}
        <dl class="fleet-node-facts">
          <div><dt>{t('Cluster')}</dt><dd>{selectedPod.cluster}</dd></div>
          <div><dt>{t('Namespace')}</dt><dd>{selectedPod.namespace}</dd></div>
          {#if listing.observed_at}<div><dt>{t('Oldest Kubernetes snapshot')}</dt><dd>{new Date(listing.observed_at * 1000).toLocaleString(undefined, { timeZoneName: 'short' })}</dd></div>{/if}
          <div><dt>{t('Status')}</dt><dd>{t(selectedPod.ready ? 'Ready' : 'Not ready')} · {t(selectedPod.phase)}</dd></div>
          <div><dt>{t('Workload')}</dt><dd>{t(selectedPod.workload?.kind ?? 'Unknown')} {selectedPod.workload?.name ?? ''}</dd></div>
          <div><dt>{t('Node')}</dt><dd>
            {#if selectedPod.node}
              <button class="text-button" type="button" onclick={event => openAssignedNode(selectedPod, event)}>{selectedPod.node}</button>
            {:else}—{/if}
          </dd></div>
        </dl>
      {:else}
        <p class="fleet-details">{t(listing ? 'The selected pod is outside this page.' : 'Loading…')}</p>
      {/if}
    </section>
  {:else}
    <section class="panel fleet-node-detail">
      <div class="panel-heading">
        <h2 tabindex="-1" bind:this={detailTitle}>{node} <small class="muted">{detailCluster}</small></h2>
        <button class="secondary" type="button" onclick={closeNode}>{t('Close')}</button>
      </div>
      {#if detailError}<p class="fleet-details error" role="alert">{t(detailError)}</p>{/if}
      {#if detail}
        <dl class="fleet-node-facts">
          <div><dt>{t('Status')}</dt><dd>{t(detail.node.ready ? 'Ready' : 'Not ready')}</dd></div>
          <div><dt>{t('Role')}</dt><dd>{nodeRoles(detail.node, t)}</dd></div>
          <div><dt>{t('Virtual machine')}</dt><dd>{detail.placement?.vm_name ?? '—'}</dd></div>
          <div><dt>{t('Physical host')}</dt><dd>{detail.placement?.host ?? '—'}</dd></div>
          <div><dt>{t('Region')} / {t('Zone')} / {t('Site')}</dt><dd>{[detail.placement?.region, detail.placement?.zone, detail.placement?.site].filter(Boolean).join(' / ') || '—'}</dd></div>
        </dl>
        <div class="fleet-details">
          {#if detail.observed_at}<small class="muted">{t('Last successful observation')} · {new Date(detail.observed_at * 1000).toLocaleString(undefined, { timeZoneName: 'short' })}</small>{/if}
          {#if states[detail.cluster_state]}<span class="muted">{t(states[detail.cluster_state])}</span>{/if}
          <button class="secondary" type="button" data-fleet-focus="node-pods" onclick={showNodePods}>{t('Pods')} · {number(detail.pod_count)}</button>
        </div>
      {:else if !detailError}
        <p class="fleet-details" role="status">{t('Loading…')}</p>
      {/if}
    </section>
  {/if}
  {/snippet}
  {#snippet inspectorList()}
  <section class="panel" aria-busy={busy}>
    <div class="panel-heading">
      <h2>{t(view === 'clusters' ? 'Clusters' : view === 'nodes' ? 'Nodes' : 'Pods')} · {number(listing?.total)}</h2>
      {#if view !== 'clusters' && (cluster || clusters.length === 1)}
        <button class="secondary" type="button" data-fleet-focus="kubernetes-details" onclick={(event) => {
          event.currentTarget.focus({ preventScroll: true });
          savePosition();
          openCluster(cluster || clusters[0], region);
        }}>{t('Kubernetes details')}</button>
      {/if}
    </div>
    <div class="fleet-details filter-row">
      <input bind:this={listSearch} type="search" maxlength="253" aria-label={t('Search')} placeholder={t('Search')} bind:value={query} oninput={filter} />
      {#if view === 'nodes' && worker}
        <button type="button" class="secondary" onclick={() => { worker = ''; filter(); }}>{worker} ×</button>
      {/if}
      {#if view === 'pods' && node}
        <button type="button" class="secondary" onclick={() => { node = ''; filter(); }}>{node} ×</button>
      {/if}
      {#if view === 'pods' && workload}
        <button type="button" class="secondary" onclick={() => { workload = ''; filter(); }}>{t(workload)} ×</button>
      {/if}
      {#if view === 'nodes'}
        <button type="button" class="secondary" aria-pressed={layout === 'grid'} onclick={() => {
          layout = layout === 'grid' ? 'table' : 'grid';
          remember();
        }}>{t('Node grid')}</button>
      {/if}
      <select aria-label={t('Status')} bind:value={status} onchange={filter}>
        {#each statuses as item}<option value={item}>{t(labels[item])}</option>{/each}
      </select>
    </div>
    {#if listError}<p role="alert" class="error">{t(listError)}</p>{/if}
    {#if listing?.rows.length}
      <div class="table-scroll">
        {#if view === 'nodes' && layout === 'grid'}
          <ul class="node-grid">
            {#each listing.rows as row (row.cluster + '/' + row.name)}
              <li><button class="secondary" type="button"
                data-fleet-focus={JSON.stringify(['node', row.cluster, row.name])} onclick={(event) => openNode(row, event)}>
                <strong>{row.name}</strong>
                <span class:node-warning={!row.ready}>{row.ready ? '✓' : '○'} {t(row.ready ? 'Ready' : 'Not ready')}</span>
                {#if !cluster && clusters.length > 1}<small class="muted">{row.cluster}</small>{/if}
              </button></li>
            {/each}
          </ul>
        {:else if view === 'clusters'}
          <table class="admin-table" role={'table'}>
            <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Cluster')}</th><th role={'columnheader'} scope="col">{t('Status')}</th><th role={'columnheader'} scope="col">{t('Ready nodes')}</th><th role={'columnheader'} scope="col">{t('Control plane')}</th><th role={'columnheader'} scope="col">{t('Kubernetes workers')}</th><th role={'columnheader'} scope="col">{t('Running pods')}</th><th role={'columnheader'} scope="col">{t('Last successful observation')}</th></tr></thead>
            <tbody role={'rowgroup'}>
              {#each listing.rows as row (row.id)}
                <tr role={'row'}>
                  <th role={'rowheader'} scope="row"><button type="button" class="text-button" data-fleet-focus={JSON.stringify(['cluster', row.id])} onclick={() => showClusterNodes(row.id)}>{row.id}</button></th>
                  <td role={'cell'} data-label={t('Status')}>{t(observationLabels[row.cluster_state])}</td>
                  <td role={'cell'} data-label={t('Ready nodes')}>{row.counts ? number(row.counts.ready_nodes) + ' / ' + number(row.counts.nodes) : '—'}</td>
                  <td role={'cell'} data-label={t('Control plane')}>{number(row.counts?.control_plane_nodes)}</td>
                  <td role={'cell'} data-label={t('Kubernetes workers')}>{number(row.counts?.worker_nodes)}</td>
                  <td role={'cell'} data-label={t('Running pods')}>{number(row.counts?.running_pods)}</td>
                  <td role={'cell'} data-label={t('Last successful observation')}>
                    {row.observed_at ? new Date(row.observed_at * 1000).toLocaleString() : '—'}
                    {#if row.failed_at}<small class="muted">{t('Last failed observation')} · {new Date(row.failed_at * 1000).toLocaleString()}</small>{/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        {:else}
        <table class="admin-table" role={'table'}>
          <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Name')}</th><th role={'columnheader'} scope="col">{t('Status')}</th><th role={'columnheader'} scope="col">{view === 'pods' ? t('Nodes') : t('Role')}</th>{#if view === 'pods'}<th role={'columnheader'} scope="col">{t('Workload')}</th>{/if}</tr></thead>
          <tbody role={'rowgroup'}>
            {#each listing.rows as row (row.cluster + '/' + (view === 'pods' ? row.namespace + '/' + row.name : row.name))}
              <tr role={'row'}>
                <td role={'cell'}>{#if view === 'nodes'}<button class="text-button" type="button" data-fleet-focus={JSON.stringify(['node', row.cluster, row.name])} onclick={(event) => openNode(row, event)}>{row.name}</button>{:else}<button class="text-button" type="button" aria-expanded={podSelection === podKey(row)} onclick={event => openPod(row, event.currentTarget)}>{row.name}</button>{/if}{#if clusters.length > 1 && !cluster} <small class="muted">{row.cluster}</small>{/if}{#if view === 'pods'} <small class="muted">{row.namespace}</small>{/if}</td>
                <td role={'cell'} data-label={t('Status')}>{t(row.ready ? 'Ready' : 'Not ready')}{#if row.phase} · {t(row.phase)}{/if}</td>
                <td role={'cell'} data-label={t(view === 'pods' ? 'Nodes' : 'Role')}>
                  {#if view === 'pods'}
                    {#if row.node}<button type="button" class="text-button" data-fleet-focus={JSON.stringify(['pod', row.cluster, row.namespace, row.name])} onclick={(event) => openAssignedNode(row, event)}>{row.node}</button>{:else}—{/if}
                  {:else}
                    {nodeRoles(row, t)}
                  {/if}
                </td>
                {#if view === 'pods'}<td role={'cell'} data-label={t('Workload')}>{t(row.workload?.kind ?? 'Unknown')}{#if row.workload?.name}<small class="muted">{row.workload.name}</small>{/if}</td>{/if}
              </tr>
            {/each}
          </tbody>
        </table>
        {/if}
      </div>
      <ListPagination {t} {busy} size={pageSize} sizes={[25, 50, 100]}
        resize={size => { pageSize = size; filter(); }}
        first={offset + 1} last={offset + listing.rows.length} total={number(listing.total)}
        previous={offset ? () => { podSelection = ''; void loadList(previousPageOffset(listing, offset)); } : undefined}
        next={listing.next_offset == null ? undefined : () => { podSelection = ''; void loadList(listing.next_offset); }} />
    {:else if !busy && listing}
      <p class="fleet-details">{t(states[listing.cluster_state] ?? 'No matching resources')}</p>
    {:else if busy && !listing}
      <p class="fleet-details" role="status">{t('Loading…')}</p>
    {/if}
  </section>
  {/snippet}
  <ResourceInspector list={inspectorList} singleColumnDetail close={view === 'pods' ? closePod : closeNode}
    detail={(view === 'nodes' && detailCluster && node) || (view === 'pods' && podSelection) ? inspectorDetail : undefined} />
{/if}

<style>
  .fleet-tabs, .fleet-details { display:flex; flex-wrap:wrap; align-items:center; gap:.75rem; }
  .fleet-tabs { margin-bottom:1rem; }
  .fleet-tabs [aria-pressed="true"] { color:white; background:#155d4b; }
  .fleet-details { padding:1rem; }
  .fleet-metrics { display:grid; grid-template-columns:repeat(auto-fit, minmax(140px, 1fr)); gap:.75rem; margin-bottom:1rem; }
  .fleet-metrics button, .fleet-static-metric { display:grid; align-content:start; gap:.4rem; text-align:left; }
  .fleet-static-metric { border:1px solid #d6e0da; border-radius:.65rem; background:white; padding:.7rem 1rem; }
  .fleet-metrics strong { font-size:1.6rem; font-variant-numeric:tabular-nums; }
  .fleet-node-detail { margin-bottom:1rem; }
  .fleet-node-facts { display:grid; grid-template-columns:repeat(auto-fit,minmax(9rem,1fr)); gap:.75rem; margin:1rem; }
  .fleet-node-facts dt { color:var(--muted); }
  .fleet-node-facts dd { margin:.25rem 0 0; overflow-wrap:anywhere; }
  .host-observation-issues, .node-grid { list-style:none; margin:0; padding:.25rem 1rem 1rem; }
  .host-observation-issues li { display:flex; flex-wrap:wrap; align-items:baseline; gap:.6rem; padding:.5rem 0; }
  .node-grid { display:grid; grid-template-columns:repeat(auto-fill,minmax(9rem,1fr)); gap:.65rem; }
  .node-grid button { display:grid; gap:.2rem; inline-size:100%; text-align:left; white-space:normal; overflow-wrap:anywhere; }
  .node-grid span { color:#155d4b; }
  .node-grid .node-warning { color:#992e22; }
  td small { display:block; }
</style>
