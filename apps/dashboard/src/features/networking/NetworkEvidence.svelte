<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { previousPageOffset, observationOptions, observationRefreshMs } from "../../shared/observability/observation.js";
  import { onMount, tick } from 'svelte';

  let { api, t, cluster = '', region = '', hostId = '', initialStatus = '', manage = false, openManagement, openHost } = $props();
  const states = {
    connected: 'NIC verified', reserved: 'Reserved', unknown: 'Unverified',
    stale: 'Collection delayed', inactive: 'Link inactive', missing: 'VM missing', mismatch: 'NIC or zone mismatch'
  };
  const title = { vpcs: 'VPCs', subnets: 'Subnets', ports: 'Network ports', policy: 'Security groups and rules' };
  let level = $state('ports');
  let vpc = $state('');
  let subnet = $state('');
  let portId = $state('');
  let query = $state('');
  let status = $state('');
  let data = $state(null);
  let scopeLabel = $derived([
    cluster, data?.host, region === 'unassigned' ? t('Unassigned region') : data?.region_name ?? (vpc ? data?.rows[0]?.region ?? '' : ''),
    vpc ? data?.vpc ?? data?.rows[0]?.vpc ?? (selected?.vpc_id === vpc ? selected.vpc : '') : '',
    subnet ? data?.subnet ?? data?.rows[0]?.subnet ?? (selected?.subnet_id === subnet ? selected.subnet : '') : ''
  ].filter(Boolean).join(' · '));
  let offset = $state(0);
  let busy = $state(false);
  let saving = $state(false);
  let error = $state('');
  let controller;
  let position;
  let detailError = $state('');
  let selected = $state(null);
  let port = $state('');
  let host = $state('');
  let vm = $state('');
  let bridge = $state('');
  let tap = $state('');
  let bindingCluster = $state('');
  let bindingNode = $state('');

  function when(value) { return value ? new Date(value).toLocaleString() : '—'; }

  function scope() {
    const params = new URLSearchParams();
    if (cluster) params.set('cluster', cluster);
    if (region) params.set('region', region);
    if (hostId) params.set('host', hostId);
    return params;
  }

  function readLocation() {
    if (manage) return;
    const params = new URLSearchParams(window.location.search);
    const next = params.get('network');
    vpc = params.get('vpc') || '';
    subnet = vpc ? params.get('subnet') || '' : '';
    portId = params.get('port') || '';
    level = hostId ? 'ports' : vpc && ['subnets', 'policy'].includes(next) ? next
      : next === 'ports' || portId || subnet ? 'ports' : 'vpcs';
    const nextStatus = params.get('status') ?? initialStatus;
    status = states[nextStatus] ? nextStatus : '';
    query = params.get('q') || '';
  }

  function savePosition() {
    if (manage) return;
    const focus = document.activeElement?.dataset?.networkFocus;
    history.replaceState({
      ...history.state, networkPosition: { focus, offset, scroll: window.scrollY }
    }, '', window.location.href);
  }

  function writeLocation(push = false) {
    if (manage) return;
    const url = new URL(window.location.href);
    const values = { network: level, vpc, subnet, port: portId, q: query.trim(), status };
    for (const [key, value] of Object.entries(values)) {
      if (value) url.searchParams.set(key, value);
      else url.searchParams.delete(key);
    }
    if (push && url.href !== window.location.href) {
      const state = { ...history.state };
      delete state.networkPosition;
      history.pushState(state, '', url);
    } else {
      history.replaceState(history.state, '', url);
    }
  }

  function choose(nextLevel, nextVpc = vpc, nextSubnet = '') {
    savePosition();
    data = null;
    selected = null;
    portId = '';
    position = null;
    level = nextLevel;
    vpc = nextVpc;
    subnet = nextSubnet;
    query = '';
    writeLocation(true);
    void load();
  }

  async function restorePosition() {
    if (!position) return;
    const { focus, scroll } = position;
    position = null;
    await tick();
    [...document.querySelectorAll('[data-network-focus]')]
      .find(element => element.dataset.networkFocus === focus)?.focus({ preventScroll: true });
    if (Number.isFinite(scroll)) window.scrollTo({ top: scroll, behavior: 'instant' });
  }

  async function load(next = position?.offset ?? 0) {
    controller?.abort();
    const request = new AbortController();
    controller = request;
    busy = true;
    error = '';
    detailError = '';
    const base = '/api/monitor/networks';
    const params = scope();
    const path = level === 'ports' ? base : level === 'policy'
      ? base + '/' + encodeURIComponent(vpc) + '/policy' : base + '/' + level;
    params.set('offset', next);
    if (level !== 'policy') {
      for (const [key, value] of Object.entries({ vpc, subnet, q: query, status })) {
        if (value) params.set(key, value);
      }
    }
    const options = observationOptions(request.signal);
    try {
      const result = await api(path + '?' + params, options);
      if (request.signal.aborted) return;
      if (next && result.total && !result.rows.length) return load(0);
      data = result;
      offset = next;
      void restorePosition();
      if (manage && selected) selected = data.rows.find(row => row.port_id === selected.port_id) ?? null;
      if (!manage && portId && level === 'ports') {
        const inspectedPort = portId;
        try {
          const detail = scope();
          for (const [key, value] of Object.entries({ vpc, subnet, port: inspectedPort })) {
            if (value) detail.set(key, value);
          }
          const result = await api(base + '?' + detail, options);
          if (!request.signal.aborted && portId === inspectedPort) {
            selected = result.rows[0] ?? null;
            if (!selected) detailError = 'Port not found in this scope.';
          }
        } catch (failure) {
          if (!request.signal.aborted && portId === inspectedPort) detailError = failure.message;
        }
      }
    } catch (failure) {
      if (!request.signal.aborted) error = failure.message;
    } finally {
      if (controller === request) busy = false;
    }
  }

  function inspect(row) {
    savePosition();
    selected = row;
    if (manage) {
      if (row.state === 'reserved') port = row.port_id;
    } else {
      portId = row.port_id;
      writeLocation(true);
    }
  }

  function closePort() {
    const id = selected?.port_id;
    selected = null;
    portId = '';
    detailError = '';
    writeLocation();
    [...document.querySelectorAll('[data-network-focus]')]
      .find(element => element.dataset.networkFocus === id)?.focus();
  }

  function filter() {
    writeLocation();
    void load(0);
  }

  function restore(event) {
    readLocation();
    data = null;
    selected = null;
    position = event.state?.networkPosition;
    void load();
  }

  async function bind(event) {
    event.preventDefault();
    if (saving) return;
    saving = true;
    error = '';
    try {
      await api('/api/settings/internal-network/ports/' + encodeURIComponent(port.trim()) + '/binding', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          host_id: host.trim(), vm_id: vm.trim(), bridge: bridge.trim(), tap: tap.trim(),
          cluster_id: bindingCluster.trim() || null, node_uid: bindingNode.trim() || null
        })
      });
      await load(offset);
    } catch (failure) {
      error = failure.message;
    } finally {
      saving = false;
    }
  }

  onMount(() => {
    readLocation();
    void load();
    if (!manage) window.addEventListener('popstate', restore);
    const timer = setInterval(() => { if (!busy && !saving) void load(offset); }, observationRefreshMs);
    return () => {
      clearInterval(timer);
      controller?.abort();
      if (!manage) window.removeEventListener('popstate', restore);
    };
  });
</script>

{#if !manage}
  <PageHeader>
    <div>
      <h1>{t('VPCs and network ports')}</h1>
      {#if scopeLabel}<p class="muted">{scopeLabel}</p>{/if}
      {#if data && level !== 'policy'}<p class="muted">{t('Last NIC verification')} · {when(data.last_confirmed_at)}</p>{/if}
    </div>
    <button class="secondary" type="button" onclick={() => load(offset)} disabled={busy}>{t('Refresh')}</button>
  </PageHeader>
  {#if !hostId}
  <div class="evidence-tabs" aria-label={t('Network views')}>
    <button type="button" class="secondary" aria-pressed={level === 'vpcs'} onclick={() => choose('vpcs', '')}>{t('VPCs')}</button>
    {#if vpc}
      <button type="button" class="secondary" aria-pressed={level === 'subnets'} onclick={() => choose('subnets')}>{t('Subnets')}</button>
    {/if}
    <button type="button" class="secondary" aria-pressed={level === 'ports'} onclick={() => choose('ports', vpc, subnet)}>{t('Ports')}</button>
    {#if vpc}
      <button type="button" class="secondary" aria-pressed={level === 'policy'} onclick={() => choose('policy')}>{t('Policy')}</button>
    {/if}
  </div>
  {/if}
{/if}
{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
<section class="panel" aria-busy={busy}>
  <div class="panel-heading"><h2>{t(title[level])} · {data?.total ?? '—'}</h2></div>
  {#if level !== 'policy'}
  <p class="evidence-form muted">{t('NIC verification checks the VM interface, not end-to-end connectivity.')}</p>
  <form class="evidence-form filter-row" onsubmit={(event) => { event.preventDefault(); filter(); }}>
    <input type="search" placeholder={t('Search')} aria-label={t('Search')} maxlength="253" bind:value={query} />
    <select aria-label={t('Status')} bind:value={status} onchange={filter}>
      <option value="">{t('All')}</option>
      {#each Object.entries(states) as [value, label]}<option value={value}>{t(label)}</option>{/each}
    </select>
    <button class="secondary" type="submit" disabled={busy}>{t('Search')}</button>
  </form>
  {:else}
    <div class="evidence-form">
      <p class="muted">{t('These are the saved rules. Enforcement on the host has not been verified.')}</p>
      {#if openManagement && data?.project_id === 'default'}
        <button class="secondary" type="button" onclick={() => openManagement(vpc)}>{t('Open in management')}</button>
      {/if}
    </div>
  {/if}
  {#if data?.rows.length}
    <div class="table-scroll">
      {#if level === 'vpcs' || level === 'subnets'}
        <table class="admin-table" role={'table'}>
          <thead role={'rowgroup'}>
            <tr role={'row'}>
              {#each [level === 'vpcs' ? 'VPC' : 'Subnet', 'Location', 'Verified NICs / ports', 'Reserved', 'Unverified, stale or mismatched', 'Running Pods on confirmed nodes', 'Last NIC verification'] as column (column)}
                <th role={'columnheader'} scope="col">{t(column)}</th>
              {/each}
            </tr>
          </thead>
          <tbody role={'rowgroup'}>
            {#each data.rows as row (row.subnet_id ?? row.vpc_id)}
              <tr role={'row'}>
                <td role={'cell'}>
                  <button type="button" class="text-button" data-network-focus={row.subnet_id ?? row.vpc_id}
                    onclick={() => choose(level === 'vpcs' ? 'subnets' : 'ports', row.vpc_id, row.subnet_id ?? '')}>
                    {row.subnet ?? row.vpc}
                  </button>
                  {#if row.prefix}<small class="muted">{row.prefix}{#if row.external_dhcp} · {t('External DHCP')}{/if}</small>{/if}
                </td>
                <td role={'cell'} data-label={t('Location')}>{[row.region, row.zone].filter(Boolean).join(' / ')}</td>
                <td role={'cell'} data-label={t('Verified NICs / ports')}>{row.connected_ports} / {row.port_count}</td>
                <td role={'cell'} data-label={t('Reserved')}>{row.reserved_ports}</td>
                <td role={'cell'} data-label={t('Unverified, stale or mismatched')}>{row.unverified_ports}</td>
                <td role={'cell'} data-label={t('Running Pods on confirmed nodes')}>{row.running_pods ?? '—'}</td>
                <td role={'cell'} data-label={t('Last NIC verification')}>{when(row.last_confirmed_at)}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else if level === 'policy'}
        <table class="admin-table" role={'table'}>
          <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('Security group')}</th><th role={'columnheader'} scope="col">{t('Peer security group')}</th><th role={'columnheader'} scope="col">{t('Direction')}</th><th role={'columnheader'} scope="col">{t('Protocol')}</th><th role={'columnheader'} scope="col">{t('Port')}</th></tr></thead>
          <tbody role={'rowgroup'}>
            {#each data.rows as row}
              <tr role={'row'}>
                <td role={'cell'}>{row.group_name}</td>
                <td role={'cell'} data-label={t('Peer security group')}>{row.peer_name ?? '—'}</td>
                <td role={'cell'} data-label={t('Direction')}>{row.direction ? t(row.direction) : '—'}</td>
                <td role={'cell'} data-label={t('Protocol')}>{row.protocol?.toUpperCase() ?? '—'}</td>
                <td role={'cell'} data-label={t('Port')}>{row.port ?? '—'}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      {:else}
      <table class="admin-table" role={'table'}>
        <thead role={'rowgroup'}><tr role={'row'}><th role={'columnheader'} scope="col">{t('VPC')}</th><th role={'columnheader'} scope="col">{t('Subnet')}</th><th role={'columnheader'} scope="col">{t('Private IP')}</th><th role={'columnheader'} scope="col">{t('KVM host')}</th><th role={'columnheader'} scope="col">{t('Status')}</th></tr></thead>
        <tbody role={'rowgroup'}>
          {#each data.rows as row (row.port_id)}
            <tr role={'row'}>
              <td role={'cell'}>{row.vpc}<small class="muted">{row.region}</small></td>
              <td role={'cell'} data-label={t('Subnet')}>{row.subnet}<small class="muted">{row.zone}</small></td>
              <td role={'cell'} data-label={t('Private IP')}><button class="text-button" type="button" aria-pressed={selected?.port_id === row.port_id} data-network-focus={row.port_id} onclick={() => inspect(row)}>{row.address}</button></td>
              <td role={'cell'} data-label={t('KVM host')}>{row.worker_name ?? '—'}</td>
              <td role={'cell'} data-label={t('Status')}>{t(states[row.state])}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      {/if}
    </div>
    <div class="evidence-form">
      <button class="secondary" type="button" disabled={busy || !offset} onclick={() => load(previousPageOffset(data, offset))}>{t('Previous')}</button>
      <span>{offset + 1}–{offset + data.rows.length} / {data.total}</span>
      <button class="secondary" type="button" disabled={busy || data.next_offset == null} onclick={() => load(data.next_offset)}>{t('Next')}</button>
    </div>
  {:else if data}<p class="evidence-form">{t('No matching resources')}</p>
  {:else if busy}<p class="evidence-form" role="status">{t('Loading…')}</p>{/if}
</section>
{#if detailError}<p role="alert" class="error">{t(detailError)}</p>{/if}
{#if selected}
  <section class="panel">
    <div class="panel-heading">
      <h2>{selected.address} · {t(states[selected.state])}</h2>
      <button class="secondary" type="button" onclick={closePort}>{t('Close')}</button>
    </div>
    <dl class="evidence-form">
      <div><dt>{t('Port ID')}</dt><dd>{selected.port_id}</dd></div>
      <div><dt>{t('VM UUID')}</dt><dd>{selected.vm_id ?? '—'}</dd></div>
      <div><dt>{t('KVM host')}</dt><dd>
        {#if openHost && selected.host_id}
          <button class="text-button" type="button" onclick={() => openHost(selected.host_id)}>{selected.worker_name}</button>
        {:else}{selected.worker_name ?? '—'}{/if}
      </dd></div>
      <div><dt>{t('Security group')}</dt><dd>{selected.security_groups?.join(', ') || '—'}</dd></div>
      <div><dt>{t('MAC address')}</dt><dd>{selected.mac}</dd></div>
      <div><dt>{t('Bridge')}</dt><dd>{selected.bridge ?? '—'}</dd></div>
      <div><dt>{t('Tap')}</dt><dd>{selected.tap ?? '—'}</dd></div>
      <div><dt>{t('Last NIC verification')}</dt><dd>{when(selected.last_confirmed_at)}</dd></div>
      <div><dt>{t('Latest probe')}</dt><dd>{when(selected.observed_at)}</dd></div>
    </dl>
  </section>
{/if}
{#if manage}
  <section class="panel">
    <div class="panel-heading"><h2>{t('Register a VM NIC')}</h2></div>
    <form class="evidence-form" onsubmit={bind}>
      <label>{t('Port ID')}<input required bind:value={port} maxlength="36" /></label>
      <label>{t('Host ID')}<input required bind:value={host} maxlength="36" /></label>
      <label>{t('VM UUID')}<input required bind:value={vm} maxlength="36" /></label>
      <label>{t('Bridge')}<input required placeholder="vmo_home" bind:value={bridge} maxlength="15" /></label>
      <label>{t('Tap')}<input required placeholder="vmp_guest" bind:value={tap} maxlength="15" /></label>
      <label>{t('Cluster')}<input bind:value={bindingCluster} maxlength="63" /></label>
      <label>{t('Node UID')}<input bind:value={bindingNode} maxlength="36" /></label>
      <button type="submit" class="primary" disabled={saving}>{t('Register')}</button>
    </form>
  </section>
{/if}

<style>
  .evidence-form { display:flex; flex-wrap:wrap; align-items:end; gap:.8rem; padding:1rem; }
  .evidence-form label { display:grid; gap:.25rem; }
  .evidence-form dd { margin:0; overflow-wrap:anywhere; }
  .evidence-tabs { display:flex; flex-wrap:wrap; gap:.75rem; margin:0 0 1rem; }
  .evidence-tabs [aria-pressed="true"] { color:white; background:#155d4b; }
  td small { display:block; }
</style>
