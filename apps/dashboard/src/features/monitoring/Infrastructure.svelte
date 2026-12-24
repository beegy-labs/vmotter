<script>
  import { createFleetEventReader } from "../../shared/observability/monitor-client.js";
  import MetricStrip from '../../shared/ui/MetricStrip.svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  import { observationOptions, observationRefreshMs } from "../../shared/observability/observation.js";
  import WorkerGroupCapacityTable from "../../shared/ui/WorkerGroupCapacityTable.svelte";
  import StoredHistory from './StoredHistory.svelte';
  import MonitoringHistory from './MonitoringHistory.svelte';
  import { onMount, untrack } from 'svelte';
  import SiteInventory from './SiteInventory.svelte';
  import { sumMeasurements as sum, formatMebibytes, formatNullableNumber as number } from '../../shared/format/format-metrics.js';

  let { api, t, section, open } = $props();
  const readFleetEvents = untrack(() => createFleetEventReader(api));
  let summary = $state(null);
  let error = $state('');
  let request = $state(null);
  let updated = $state(null);
  let events = $state(null);
  let eventError = $state('');
  let groupSearch = $state('');
  let chart = $state();
  let groups = $derived(summary?.vks_global?.groups ?? []);
  let visibleGroups = $derived(groups.filter(group =>
    [group.project, group.name ?? group.id, group.id].some(value => value.toLowerCase().includes(groupSearch.trim().toLowerCase()))));
  let capacities = $derived((summary?.site_inventory?.servers ?? [])
    .filter(server => server.observation?.state === 'current' && server.observation.capacity)
    .map(server => server.observation.capacity));

  let assigned = $derived(sum(capacities, 'allocated_vcpus'));
  let budget = $derived(sum(capacities, 'allocatable_vcpus'));
  let unavailable = $derived(summary ? summary.configured_hosts - summary.reachable_hosts : 0);

  let lastEventsCheck = -Infinity;

  async function refresh() {
    if (request) return;
    const active = new AbortController();
    request = active;
    let activity;
    try {
      const options = observationOptions(active.signal);
      const checkEvents = section === 'fleet' && Date.now() - lastEventsCheck >= 30_000;
      if (checkEvents) lastEventsCheck = Date.now();
      activity = checkEvents ? readFleetEvents(new URLSearchParams({recent: 'true'}), options)
        .then(result => {
          if (!active.signal.aborted) {
            events = result.rows.slice(0, 5);
            eventError = '';
          }
        }, failure => {
          if (!active.signal.aborted) {
            if ([401, 403].includes(failure.status)) events = null;
            eventError = failure.message;
          }
        }) : null;
      const result = await api('/api/monitor/summary', options);
      if (active.signal.aborted) return;
      summary = result;
      updated = new Date();
      error = '';
    } catch (failure) {
      if (!active.signal.aborted) error = failure.message;
    } finally {
      await activity;
      if (request === active) request = null;
    }
  }

  onMount(() => {
    if (section === 'edge-history') return;
    void refresh();
    const timer = section === 'resource-history' ? undefined : setInterval(refresh, observationRefreshMs);
    return () => { request?.abort(); clearInterval(timer); };
  });
</script>

{#snippet stat(label, value, unit = '')}
  <div><dt>{t(label)}</dt><dd>{value}{#if unit} <small>{unit}</small>{/if}</dd></div>
{/snippet}

<PageHeader>
  <div>
    <h1>{t(pageTitles[section])}</h1>
    {#if updated && section !== 'resource-history'}<small class="muted">{t('Last refreshed')} · {updated.toLocaleTimeString()}</small>{/if}
  </div>
  <div class="action-list">
    {#if section === 'fleet'}
      <button class="secondary" type="button" onclick={() => open('resource-history')}>{t('Resource history')}</button>
    {:else if section === 'vks'}
      <button class="secondary" type="button" onclick={() => open('fleet-diagnostics')}>{t('Kubernetes diagnostics')}</button>
    {:else if section === 'edge-history'}
      <button class="secondary" type="button" onclick={() => open('communication-paths')}>{t('Communication paths')}</button>
    {/if}
    <button class="secondary" type="button" onclick={() => {
      chart?.refresh();
      if (section !== 'edge-history') void refresh();
    }} disabled={!!request}>{t('Refresh')}</button>
  </div>
</PageHeader>

{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if section === 'edge-history'}
  <StoredHistory bind:this={chart} {api} {t} kind="edge" heading={false} />
{:else if section === 'resource-history'}
  <MonitoringHistory bind:this={chart} {api} {t} clusters={summary?.clusters ?? []} servers={summary?.site_inventory?.servers ?? []} />
{:else if !summary}
  {#if !error}<p role="status" class="muted">{t('Loading…')}</p>{/if}
{:else if section === 'fleet'}
  <div class="overview-metrics">
    <button type="button" onclick={() => open('installation-topology')}>
      <span>{t('Physical servers')}</span>
      <strong>{number(summary.site_inventory?.servers.length)}</strong>
      <small>{t('Open inventory')} →</small>
    </button>
    <button type="button" onclick={() => open('fleet-hosts')}>
      <span>{t('Nodes responding / configured')}</span>
      <strong>{number(summary.reachable_hosts)} / {number(summary.configured_hosts)}</strong>
      <small>{t('Nodes')} →</small>
    </button>
    <button type="button" onclick={() => open('fleet-networks')}>
      <span>{t('VPCs')}</span>
      <strong>{number(summary.registration?.vpcs)}</strong>
      <small>{t('VPCs and network ports')} →</small>
    </button>
    <button type="button" onclick={() => open('vks')}>
      <span>VKS · {t('Ready VKS masters / total')}</span>
      <strong>{number(summary.vks_global?.masters?.ready)} / {number(summary.vks_global?.masters?.total)}</strong>
      <small>{t(pageTitles['vks'])} →</small>
    </button>
    <dl><dt>{t('Regions')} / {t('Zones')}</dt>
      <dd>{number(summary.registration?.regions)} / {number(summary.registration?.zones)}</dd>
    </dl>
  </div>
  {#if unavailable > 0}
    <section class="attention" aria-label={t('Needs attention')}>
      <span><strong>{t('Nodes without a current report')}</strong> · {number(unavailable)}</span>
      <button class="secondary" type="button" onclick={() => open('fleet-hosts')}>{t('Nodes')}</button>
    </section>
  {/if}
  <div class="overview-columns">
    <section class="panel compute-panel">
      <div class="panel-heading"><h2>{t('Compute capacity')}</h2>
        <button class="text-button" type="button" onclick={() => open('metal')}>{t('Physical servers')} →</button>
      </div>
      <div class="capacity-body">
        <dl class="capacity-numbers">
          {@render stat('Assigned vCPUs', number(assigned), 'vCPU')}
          {@render stat('Available vCPUs', number(sum(capacities, 'available_vcpus')), 'vCPU')}
          {@render stat('Available memory', capacities.length ? formatMebibytes(sum(capacities, 'available_memory_mib')) : '—')}
        </dl>
        {#if budget > 0 && assigned != null}
          <div class="capacity-bar">
            <span>{t('Assigned vCPUs')} · {number(assigned)} / {number(budget)}</span>
            <meter aria-label={t('Assigned vCPUs')} min="0" max={budget} value={Math.min(assigned, budget)}>{number(assigned)}</meter>
          </div>
        {/if}
        <small>{t('Hosts with current capacity data')} · {capacities.length} / {number(summary.configured_hosts)}</small>
      </div>
    </section>
    <section class="panel dhcp-panel">
      <div class="panel-heading"><h2>{t('Network status')}</h2>
        <button type="button" class="text-button" onclick={() => open('edge-history')}>{t('Edge traffic')} →</button>
      </div>
      <div class="network-status">
        {#if summary.site_inventory?.external}
          {@const pool = summary.site_inventory.external}
          <div>
            <h3>{t('External DHCP')} <small>{pool.vpc} / {pool.subnet}</small></h3>
            <span>{t('Free leases / pool size')} · <strong>{pool.matched ? number(pool.free) + ' / ' + number(pool.addresses) : '—'}</strong></span>
          </div>
        {:else}
          <span class="muted">{t('Inventory unavailable')}</span>
        {/if}
      </div>
    </section>
  </div>
{:else if section === 'metal'}
  <StoredHistory bind:this={chart} {api} {t} kind="physical" servers={summary.site_inventory?.servers ?? []} />
  <SiteInventory inventory={summary.site_inventory} {t} region="" openHosts={() => open('fleet-hosts')} showNetwork={false} />
{:else}
  {#if summary.managed_vks}
    {@const service = summary.vks_global}
    <MetricStrip>
      {@render stat('Ready VKS masters / total', number(service?.masters?.ready) + ' / ' + number(service?.masters?.total))}
      {@render stat('Active worker groups', number(service?.active_groups))}
      {@render stat('Ready managed workers / target', number(service?.managed_workers?.ready) + ' / ' + number(service?.managed_workers?.desired))}
      <div><dt>{t('Running project pods')}</dt><dd>{number(service?.running_pods?.project)}</dd>
        <small class="muted">{t('Running pods in cluster')} · {number(service?.running_pods?.total)}</small>
      </div>
    </MetricStrip>
    <StoredHistory bind:this={chart} {api} {t} kind="vks" clusters={summary.clusters ?? []} />

      <section class="panel">
        <div class="panel-heading"><h2>{t('VKS worker groups')}</h2>
          <small>{t('All regions')}</small>
        </div>
        {#if groups.length}
          <div class="list-toolbar">
            <label>{t('Search by project or group')}<input type="search" bind:value={groupSearch} /></label>
            <small>{visibleGroups.length} / {groups.length}</small>
          </div>
        {/if}
        <WorkerGroupCapacityTable groups={visibleGroups} total={service?.groups.length ?? null} {t} />
      </section>
  {:else}
    <p class="muted">{t('VKS is not configured.')}</p>
  {/if}
{/if}

{#if section === 'fleet'}
    <section class="panel">
      <div class="panel-heading"><h2>{t('Recent host changes')}</h2>
        <button type="button" class="text-button" onclick={() => open('fleet-events')}>{t('View events')} →</button>
      </div>
      {#if eventError}<p class="activity-message muted" role="status">{t(eventError)}</p>{/if}
      {#if events?.length}
        <ul class="activity-list">
          {#each events as event (event.id)}
            <li>
              <div><strong>{event.worker_name}</strong> · {t(event.action === 'registered' ? 'Registered' : 'Updated')}
                <small>{[event.region, event.zone, event.site].filter(Boolean).join(' / ') || t('Unassigned region')}</small>
              </div>
              <time datetime={event.recorded_at}>{new Date(event.recorded_at).toLocaleString()}</time>
            </li>
          {/each}
        </ul>
      {:else if !eventError}
        <p class="activity-message muted">{t(events ? 'No matching resources' : 'Loading…')}</p>
      {/if}
    </section>
{/if}

<style>
  .overview-metrics, .overview-columns { display: grid; gap: .8rem; margin-bottom: .9rem; }
  .overview-metrics { grid-template-columns: repeat(5, minmax(0, 1fr)); background:var(--line); gap:1px; border:1px solid var(--line); border-radius:var(--radius); overflow:hidden; }
  .overview-metrics > * { display: grid; align-content: start; justify-items: start; gap: .25rem; margin: 0; padding: .8rem .95rem; border:0; border-radius:0; overflow-wrap:anywhere; background: #fff; text-align: left; white-space: normal; }
  .overview-metrics button:focus-visible { outline-offset:-3px; }
  .overview-metrics button:hover { border-color: var(--accent); background: #f8fbf9; }
  .overview-metrics :is(dt, button > span), .capacity-numbers dt { color: var(--muted); font-size: .78rem; font-weight: 650; }
  .overview-metrics :is(strong, dd) { margin: 0; font-size: 1.55rem; font-weight: 730; line-height: 1.25; font-variant-numeric: tabular-nums; }
  .overview-columns {
    grid-template-columns: minmax(0, 1.6fr) minmax(0, 1fr);
    grid-template-areas: 'compute dhcp';
  }
  .compute-panel { grid-area: compute; }
  .dhcp-panel { grid-area: dhcp; }
  .overview-columns .panel { margin-bottom: 0; }
  .capacity-body, .network-status { padding: 1rem; }
  .capacity-numbers { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); gap: .7rem; margin: 0 0 .75rem; }
  .capacity-numbers dd { margin: .25rem 0 0; font-size: 1.25rem; font-weight: 730; font-variant-numeric: tabular-nums; }
  .capacity-numbers dd small { margin-inline-start: .2rem; }
  .capacity-bar { display: grid; gap: .25rem; margin-bottom: .55rem; color: var(--muted); font-size: .8rem; }
  .capacity-bar meter { width: 100%; height: .9rem; }
  meter::-webkit-meter-optimum-value { background: #268063; }
  .network-status { display: grid; gap: .75rem; }
  .network-status h3 { margin: 0 0 .25rem; font-size: .88rem; }
  .activity-message { padding: .85rem 1rem; margin: 0; }
  .activity-list { list-style: none; margin: 0; padding: 0 .9rem; }
  .activity-list li { display: flex; flex-wrap: wrap; align-items: center; justify-content: space-between; gap: .25rem .75rem; padding: .65rem 0; }
  .activity-list li + li { border-top: 1px solid var(--line); }
  .activity-list :is(small,time) { display: block; color: var(--muted); font-size: .76rem; }
  .attention { margin-bottom: .9rem; }
  .attention { justify-content: space-between; padding: .55rem .85rem; border: 1px solid #decba7; border-radius: var(--radius); background: #fff8e8; color: #593b17; }
  @media (max-width: 1000px) {
    .overview-metrics { grid-template-columns: repeat(2, minmax(0, 1fr)); }
    .overview-columns {
      grid-template-columns: 1fr;
      grid-template-areas: 'compute' 'dhcp';
      grid-template-rows: auto;
    }
  }
  @media (max-width: 425px) {
    .capacity-numbers { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  }
</style>
