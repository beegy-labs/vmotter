<script>
  import { createFleetEventReader } from "../../shared/observability/monitor-client.js";
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  import { previousPageOffset, observationLabels, observationOptions } from "../../shared/observability/observation.js";
  import StoredHistory from './StoredHistory.svelte';
  import HostCapacity from './HostCapacity.svelte';
  import { onMount } from 'svelte';

  let { api, t, mode, hostId = '', region = '', eventId = '', statusFilter = '', openManagement, openPorts, selectHost, selectManagedHost } = $props();
  const readFleetEvents = createFleetEventReader(api);
  let list = $state(null);
  let detail = $state(null);
  let instances = $state(null);
  let instanceOffset = $state(0);
  let instanceBusy = $state(false);
  let instanceError = $state('');
  let instanceRequest;
  let activity = $state(null);
  let eventError = $state('');
  let eventRequest;
  let anchor = null;
  let locations = $state(null);
  let query = $state('');
  let hostObservation = $state('');
  let offset = $state(0);
  let selected = $state('');
  let busy = $state(false);
  let error = $state('');
  let form = $state({ site_id: '', install_source: 'unknown', installed_at: '', deployment_run: '', version: '' });
  let siteName = $state('');
  let zoneId = $state('');
  let active;
  let viewedHost = null;
  let hostHistoryOpen = $state(false);
  let hostHistory = $state([]);
  let hostHistoryError = $state('');

  const hostObservationLabels = { ...observationLabels, current: "Reachable" };
  const date = (value) => value ? new Date(value).toLocaleString() : '—';
  const location = (item) => [item?.region, item?.zone, item?.site ?? item?.name].filter(Boolean).join(' / ') || '—';

  function editable(host) {
    return {
      site_id: host.site_id ?? '',
      install_source: host.install_source,
      installed_at: host.installed_at ? new Date(host.installed_at).toISOString() : '',
      deployment_run: host.deployment_run ?? '',
      version: host.version ?? '',
    };
  }

  let edits = $derived(detail ? updateFields.filter(([key]) => form[key] !== editable(detail)[key]) : []);
  let changed = $derived(edits.length > 0);

  function formValue(key, value) {
    if (key === 'site_id') return location(locations?.sites.find(site => site.id === value));
    if (key === 'install_source') return value ? t(value) : '—';
    return value || '—';
  }

  async function refresh(next = 0, keepAnchor = false) {
    active?.abort();
    const request = new AbortController();
    active = request;
    busy = true;
    error = '';
    try {
      const params = new URLSearchParams({q: query.trim(), offset: next});
      if (region) params.set('region', region);
      if (mode === 'hosts' && hostObservation) params.set('status', hostObservation);
      if (mode === 'events' && keepAnchor && anchor != null) params.set('anchor', anchor);
      const options = observationOptions(request.signal);
      const result = mode === 'events' ? await readFleetEvents(params, options)
        : await api('/api/monitor/hosts?' + params, options);
      if (request.signal.aborted) return;
      list = result;
      anchor = result.anchor ?? null;
      offset = next;
    } catch (failure) {
      if (!request.signal.aborted) error = failure.message;
    } finally {
      if (active === request) busy = false;
    }
  }

  async function openEvent(id, writeLocation = false) {
    eventRequest?.abort();
    activity = null;
    detail = null;
    viewedHost = null;
    selected = '';
    eventError = '';
    if (writeLocation) {
      const url = new URL(window.location.href);
      url.searchParams.set('event', id);
      if (url.href !== window.location.href) history.pushState(history.state, '', url);
    }
    if (!id) return;
    const request = new AbortController();
    eventRequest = request;
    const params = new URLSearchParams({event: id});
    if (region) params.set('region', region);
    try {
      const result = await readFleetEvents(params, observationOptions(request.signal));
      if (request.signal.aborted) return;
      activity = result.rows[0] ?? null;
      if (!activity) eventError = 'Event not found in this scope.';
    } catch (failure) {
      if (!request.signal.aborted) eventError = failure.message;
    }
  }

  function searchEvents(event) {
    event.preventDefault();
    if (mode === 'events') {
      const url = new URL(window.location.href);
      if (query.trim()) url.searchParams.set('q', query.trim());
      else url.searchParams.delete('q');
      history.replaceState(history.state, '', url);
    }
    void refresh();
  }

  function restoreEvent() {
    const url = new URL(window.location.href);
    if (url.searchParams.get('view') !== 'events') return;
    const nextQuery = url.searchParams.get('q') ?? '';
    if (nextQuery !== query) {
      query = nextQuery;
      void refresh();
    }
    void openEvent(url.searchParams.get('event'));
  }

  const updateFields = [
    ['site_id','Location'],
    ['install_source','Installation source'],
    ['installed_at','Installed at (UTC)'],
    ['deployment_run','Deployment run'],
    ['version','Version'],
  ];
  function eventValue(event, key, previous) {
    const metadata = previous ? event.details?.previous : event.details;
    if (key === 'site_id') return location(previous ? event.details?.previous_location : event);
    if (key === 'installed_at') return date(metadata?.[key]);
    if (key === 'install_source') return metadata?.[key] ? t(metadata[key]) : '—';
    return metadata?.[key] ?? '—';
  }

  function nodeUrl(node) {
    return '?' + new URLSearchParams({ area: 'monitor', view: 'nodes', cluster: node.cluster, nodeCluster: node.cluster, node: node.name });
  }

  async function loadInstances(id, next = 0) {
    instanceRequest?.abort();
    const request = new AbortController();
    instanceRequest = request;
    instanceBusy = true;
    instanceError = '';
    try {
      const path = '/api/monitor/hosts/' + encodeURIComponent(id) + '/instances?offset=' + next;
      const result = await api(path, observationOptions(request.signal));
      if (request.signal.aborted) return;
      if (next && !result.rows.length) return loadInstances(id);
      instances = result;
      instanceOffset = next;
    } catch (failure) {
      if (!request.signal.aborted) instanceError = failure.message;
    } finally {
      if (instanceRequest === request) instanceBusy = false;
    }
  }

  async function openHost(id) {
    const request = {};
    viewedHost = request;
    instanceRequest?.abort();
    instances = null;
    instanceError = '';
    selected = id;
    hostHistoryOpen = false;
    hostHistory = [];
    hostHistoryError = '';
    detail = null;
    error = '';
    try {
      const result = await api('/api/monitor/hosts/' + encodeURIComponent(id));
      if (viewedHost !== request) return;
      detail = result;
      form = editable(result);
      if (mode !== 'manage') void loadInstances(id);
    } catch (failure) {
      if (viewedHost === request) error = failure.message;
    }
  }

  $effect(() => {
    const host = detail?.id;
    if (!host || !hostHistoryOpen) return;
    const request = new AbortController();
    void readFleetEvents(new URLSearchParams({host}), observationOptions(request.signal)).then(result => {
      if (!request.signal.aborted) {
        hostHistory = result.rows;
        hostHistoryError = '';
      }
    }, failure => {
      if (!request.signal.aborted) hostHistoryError = failure.message;
    });
    return () => request.abort();
  });

  async function loadLocations() {
    try { locations = await api('/api/settings/fleet-sites'); }
    catch (failure) { error = failure.message; }
  }

  async function addSite(event) {
    event.preventDefault();
    if (busy) return;
    busy = true;
    error = '';
    try {
      const site = await api('/api/settings/fleet-sites', {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({name: siteName, zone_id: zoneId}),
      });
      siteName = '';
      await loadLocations();
      if (detail) form.site_id = site.id;
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function saveHost(event) {
    event.preventDefault();
    if (busy || !detail || !changed) return;
    busy = true;
    error = '';
    try {
      const id = detail.id;
      await api('/api/settings/fleet-hosts/' + id, {
        method: 'PUT', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          if_revision: detail.registration_revision,
          site_id: form.site_id || null, install_source: form.install_source,
          installed_at: form.installed_at.trim() || null, deployment_run: form.deployment_run.trim() || null,
          version: form.version.trim() || null,
        }),
      });
      await openHost(id);
      await refresh(offset);
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    hostObservation = hostObservationLabels[statusFilter] ? statusFilter : '';
    if (mode === 'events') {
      query = new URLSearchParams(window.location.search).get('q') ?? '';
      if (eventId) void openEvent(eventId);
      window.addEventListener('popstate', restoreEvent);
    }
    void refresh();
    if (hostId) void openHost(hostId);
    if (mode === 'manage') void loadLocations();
    return () => {
      active?.abort();
      eventRequest?.abort();
      instanceRequest?.abort();
      viewedHost = null;
      if (mode === 'events') window.removeEventListener('popstate', restoreEvent);
    };
  });
</script>

<PageHeader>
  <div>
    <h1>{t(mode === 'events' ? pageTitles['fleet-events'] : mode === 'manage' ? 'Host registration' : 'Nodes')}</h1>
    {#if region && list}<p class="muted">{region === 'unassigned' ? t('Unassigned region') : list.region_name ?? region}</p>{/if}
  </div>
  <button type="button" class="secondary" disabled={busy} onclick={() => refresh(offset)}>{t('Refresh')}</button>
</PageHeader>

{#if error}<p role="alert" class="error">{t(error)}</p>{/if}
<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t(mode === 'events' ? 'Registration events' : 'Registered hosts')} · {list?.total ?? '—'}</h2>
    <form class="filter-row" onsubmit={searchEvents}>
      <input aria-label={t('Search')} placeholder={t('Search')} type="search" maxlength="253" bind:value={query} />
      {#if mode === 'hosts'}
        <select aria-label={t('Status')} bind:value={hostObservation} onchange={() => {
          const url = new URL(window.location.href);
          if (hostObservation) url.searchParams.set('status', hostObservation);
          else url.searchParams.delete('status');
          history.replaceState(history.state, '', url);
          void refresh();
        }}>
          <option value="">{t('All')}</option>
          {#each Object.entries(observationLabels) as [value, label] (value)}<option {value}>{t(label)}</option>{/each}
        </select>
      {/if}
      <button type="submit" class="secondary" disabled={busy}>{t('Search')}</button>
    </form>
  </div>
  {#if list?.rows.length}
    <div class="table-scroll">
      <table class="admin-table" role={'table'}>
        <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Name')}</th>{#if mode === 'events'}<th role={'columnheader'} scope="col">{t('Event')}</th>{/if}<th role={'columnheader'} scope="col">{t('Location')}</th><th role={'columnheader'} scope="col">{t('Source')}</th><th role={'columnheader'} scope="col">{t(mode === 'events' ? 'Time' : 'Status')}</th>{#if mode === 'events'}<th role={'columnheader'} scope="col">{t('Result')}</th>{/if}</tr></thead>
        <tbody role={'rowgroup'}>
          {#each list.rows as row (row.id)}
            <tr role={'row'}>
              <td role={'cell'}><button type="button" class="text-button" aria-pressed={mode === 'events' ? activity?.id === row.id : selected === row.id}
                onclick={() => {
                  if (mode === 'events') void openEvent(row.id, true);
                  else if (mode === 'hosts' && selectHost) selectHost(row.id, hostObservation);
                  else if (mode === 'manage' && selectManagedHost) selectManagedHost(row.id);
                  else void openHost(row.id);
                }}>{row.worker_name}</button></td>
              {#if mode === 'events'}<td role={'cell'} data-label={t('Event')}>{t(row.action === 'registered' ? 'Registered' : 'Updated')}</td>{/if}
              <td role={'cell'} data-label={t('Location')}>{location(row)}</td>
              <td role={'cell'} data-label={t('Source')}>{mode === 'events' ? t(row.source) + ' · ' + row.actor : t(row.install_source)}</td>
              <td role={'cell'} data-label={t(mode === 'events' ? 'Time' : 'Status')}>{mode === 'events' ? date(row.recorded_at) : t(row.configured ? hostObservationLabels[row.observation?.state] ?? 'Waiting for observation' : 'Archived')}</td>
              {#if mode === 'events'}<td role={'cell'} data-label={t('Result')}>{t(row.result === 'applied' ? 'Applied' : 'Unknown')}</td>{/if}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if offset || list.next_offset != null}
    <div class="registry-actions">
      <button class="secondary" disabled={!offset || busy} onclick={() => refresh(previousPageOffset(list, offset), true)}>{t('Previous')}</button>
      <span>{offset + 1}–{offset + list.rows.length} / {list.total}</span>
      <button class="secondary" disabled={list.next_offset == null || busy} onclick={() => refresh(list.next_offset, true)}>{t('Next')}</button>
    </div>
    {/if}
  {:else if list}
    <p class="registry-actions">{t('No matching resources')}</p>
  {/if}
</section>

{#if eventError}<p class="error" role="alert">{t(eventError)}</p>{/if}
{#if activity}
  <section class="panel">
    <div class="panel-heading">
      <h2>{activity.worker_name} · {t(activity.action === 'registered' ? 'Registered' : 'Updated')}</h2>
      <button class="secondary" type="button" onclick={() => openHost(activity.host_id)}>{t('View host')}</button>
    </div>
    <dl class="registry-info">
      <div><dt>{t('Time')}</dt><dd>{date(activity.recorded_at)}</dd></div>
      <div><dt>{t('Location at change')}</dt><dd>{location(activity)}</dd></div>
      <div><dt>{t('Actor')}</dt><dd>{activity.actor}</dd></div>
      <div><dt>{t('Source')}</dt><dd>{t(activity.source)}</dd></div>
      <div><dt>{t('Result')}</dt><dd>{t(activity.result === 'applied' ? 'Applied' : 'Unknown')}</dd></div>
    </dl>
    {#if activity.action === 'updated'}
      <div class="table-scroll">
        <table class="admin-table" role={'table'}>
          <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Setting')}</th><th role={'columnheader'} scope="col">{t('Previous value')}</th><th role={'columnheader'} scope="col">{t('Saved value')}</th></tr></thead>
          <tbody role={'rowgroup'}>
            {#each updateFields.filter(([key]) => activity.details?.previous?.[key] !== activity.details?.[key]) as [key,label] (key)}
              <tr role={'row'}><th role={'rowheader'} scope="row">{t(label)}</th><td role={'cell'} data-label={t('Previous value')}>{eventValue(activity,key,true)}</td><td role={'cell'} data-label={t('Saved value')}>{eventValue(activity,key,false)}</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
  </section>
{/if}

{#if detail}
  <section class="panel">
    <div class="panel-heading">
      <h2>{detail.worker_name}</h2>
      {#if mode !== 'manage' && openManagement}
        <button type="button" class="secondary" onclick={() => openManagement(detail.id)}>{t('Open in management')}</button>
      {/if}
    </div>
    <div class="host-summary">
      <span>{t('Location')} · {location(detail)}</span>
      <HostCapacity observation={detail.observation} {t} />
    </div>
    <details class="metadata">
      <summary>{t('Host identifiers and configuration')}</summary>
    <dl class="registry-info">
      <div><dt>{t('Host ID')}</dt><dd class="resource-id">{detail.id}</dd></div>
      <div><dt>{t('Installation ID')}</dt><dd>{detail.installation_id}</dd></div>
      <div><dt>{t('Management source')}</dt><dd>{detail.management_source ? t(detail.management_source) : '—'}</dd></div>
      {#if detail.configuration_path}
        <div><dt>{t('Master configuration file')}</dt><dd class="mono">{detail.configuration_path}</dd></div>
      {/if}
      {#if detail.configuration_loaded_at}
        <div><dt>{t('Master configuration loaded')}</dt><dd>{date(detail.configuration_loaded_at * 1000)}</dd></div>
      {/if}
      <div><dt>{t('First registered')}</dt><dd>{date(detail.registered_at)}</dd></div>
    </dl>
    </details>
    {#if mode === 'manage' && locations}
      <form class="registry-actions" onsubmit={saveHost}>
        <label>{t('Site')}
          <select bind:value={form.site_id}>
            <option value="">{t('Unassigned')}</option>
            {#each locations.sites as site (site.id)}
              <option value={site.id}>{location(site)}</option>
            {/each}
          </select>
        </label>
        <label>{t('Installation source')}
          <select bind:value={form.install_source}>
            {#each ['unknown', 'manual', 'cli', 'ansible'] as value}<option {value}>{t(value)}</option>{/each}
          </select>
        </label>
        <label>{t('Installed at (UTC)')}<input bind:value={form.installed_at} placeholder="2026-12-16T00:00:00Z" maxlength="128" /></label>
        <label>{t('Deployment run')}<input bind:value={form.deployment_run} maxlength="128" /></label>
        <label>{t('Version')}<input bind:value={form.version} maxlength="128" /></label>
        <button type="submit" class="primary" disabled={!changed || busy}>{t('Save')}</button>
        {#if changed}
          <button type="button" class="secondary" onclick={() => openHost(detail.id)} disabled={busy}>{t('Reload host registration')}</button>
        {/if}
      </form>
      {#if changed}
        <div class="table-scroll">
          <table class="admin-table" role={'table'}>
            <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Setting')}</th><th role={'columnheader'} scope="col">{t('Saved value')}</th><th role={'columnheader'} scope="col">{t('Proposed value')}</th></tr></thead>
            <tbody role={'rowgroup'}>
              {#each edits as [key,label] (key)}
                <tr role={'row'}><th role={'rowheader'} scope="row">{t(label)}</th><td role={'cell'} data-label={t('Saved value')}>{formValue(key, editable(detail)[key])}</td><td role={'cell'} data-label={t('Proposed value')}>{formValue(key, form[key])}</td></tr>
              {/each}
            </tbody>
          </table>
        </div>
      {/if}
    {/if}
    <details class="metadata" bind:open={hostHistoryOpen}>
      <summary>{t('Change history')}</summary>
      {#if hostHistoryError}<p role="alert">{t(hostHistoryError)}</p>
      {:else if hostHistory.length}
        <ul class="registry-events">
          {#each hostHistory as item (item.id)}
            <li>{date(item.recorded_at)} · {t(item.action === 'registered' ? 'Registered' : 'Updated')} · {item.actor}</li>
          {/each}
        </ul>
      {/if}
    </details>
  </section>
{/if}

{#if detail && mode !== 'manage'}
  {#key detail.id}<StoredHistory {api} {t} kind="physical" host={detail.id} />{/key}
{/if}

{#if detail && mode !== 'manage'}
  <section class="panel" aria-busy={instanceBusy}>
    <div class="panel-heading">
      <h2>{t('Registered VM placements')}{instances ? ' · ' + instances.total : ''}</h2>
      <button class="secondary" type="button" onclick={() => openPorts(detail.id)}>{t('Network ports')}</button>
    </div>
    {#if instanceError}
      <div class="evidence-form">
        <p class="error" role="alert">{t(instanceError)}</p>
        <button class="secondary" type="button" onclick={() => loadInstances(detail.id, instanceOffset)}>{t('Retry')}</button>
      </div>
    {/if}
    {#if instances?.rows.length}
      <div class="table-scroll">
        <table class="evidence-table admin-table" role={'table'}>
          <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Virtual machine')}</th><th role={'columnheader'} scope="col">{t('VM UUID')}</th><th role={'columnheader'} scope="col">{t('Kubernetes nodes')}</th><th role={'columnheader'} scope="col">{t('Verified NICs / ports')}</th></tr></thead>
          <tbody role={'rowgroup'}>
            {#each instances.rows as row (row.id)}
              <tr role={'row'}>
                <th role={'rowheader'} scope="row">{row.name}<small class="muted resource-image">{row.image}</small></th>
                <td role={'cell'} data-label={t('VM UUID')}><code>{row.vm_id}</code></td>
                <td role={'cell'} data-label={t('Kubernetes nodes')}>
                  {#each row.nodes as node (JSON.stringify([node.cluster, node.name]))}
                    <div><a href={nodeUrl(node)}>{node.name}</a> <small class="muted">{node.cluster}</small></div>
                  {:else}—{/each}
                </td>
                <td role={'cell'} data-label={t('Verified NICs / ports')}>{row.registered_ports === 0 ? t('No registered ports') : row.connected_ports + ' / ' + row.registered_ports}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if instanceOffset || instances.next_offset != null}
      <div class="evidence-form">
        <button class="secondary" type="button" disabled={instanceBusy || !instanceOffset}
          onclick={() => loadInstances(detail.id, previousPageOffset(instances, instanceOffset))}>{t('Previous')}</button>
        <span>{instanceOffset + 1}–{instanceOffset + instances.rows.length} / {instances.total}</span>
        <button class="secondary" type="button" disabled={instanceBusy || instances.next_offset == null}
          onclick={() => loadInstances(detail.id, instances.next_offset)}>{t('Next')}</button>
      </div>
      {/if}
    {:else if instances}
      <p class="evidence-form">{t('No matching resources')}</p>
    {:else if instanceBusy}
      <p class="evidence-form" role="status">{t('Loading…')}</p>
    {/if}
  </section>
{/if}

{#if mode === 'manage' && locations}
  <section class="panel">
    <div class="panel-heading"><h2>{t('Register a site')}</h2></div>
    <form class="registry-actions" onsubmit={addSite}>
      <label>{t('Site')}<input bind:value={siteName} required maxlength="80" /></label>
      <label>{t('Zone')}
        <select bind:value={zoneId} required>
          <option value="">{t('Select')}</option>
          {#each locations.zones as zone (zone.id)}<option value={zone.id}>{zone.region} / {zone.name}</option>{/each}
        </select>
      </label>
      <button type="submit" class="secondary" disabled={busy || !locations.zones.length}>{t('Register')}</button>
    </form>
  </section>
{/if}

<style>
  .registry-actions, .registry-info { display:flex; flex-wrap:wrap; align-items:end; gap:1rem; padding:1rem; }
  .registry-info { display:grid; grid-template-columns:repeat(auto-fit,minmax(min(17rem,100%),1fr)); align-items:start; margin:0; }
  .host-summary { display:grid; padding:1rem; gap:.8rem; overflow-wrap:anywhere }
  .metadata { border-top:1px solid var(--line); padding:0 }
  .metadata summary { padding:.9rem 1rem; cursor:pointer; font-weight:600 }
  .evidence-form { display:flex; flex-wrap:wrap; gap:.75rem; padding:1rem; align-items:center }
  .evidence-table small { display:block; margin-top:.35rem; font-weight:400 }
  .evidence-table a { color:#165e55; text-underline-offset:3px }
  .evidence-table :is(th,td,code,a) { overflow-wrap:anywhere; white-space:normal }
  @media(min-width:741px) {
    .evidence-table { table-layout:fixed; width:100% }
    .evidence-table th:last-child { width:18% }
  }
  .registry-info dt { font-weight:600; }
  .registry-info dd { margin:.25rem 0 0; overflow-wrap:anywhere; }
  .registry-info > div { min-width:0; }
  .registry-actions label { display:grid; gap:.25rem; }
  .registry-events { margin:0; padding:0 1rem 1rem 2rem; }
</style>
