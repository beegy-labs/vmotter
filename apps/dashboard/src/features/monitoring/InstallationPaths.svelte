<script>
  import { formatByteRate } from '../../shared/format/format-metrics.js';
  import { onMount } from 'svelte';
  import { installationRole } from '../../shared/observability/installation-roles.js';
  import { observationOptions, observationRefreshMs } from '../../shared/observability/observation.js';
  import { routeStates } from '../../shared/observability/route-state.js';

  let { api, t, kind, scope, serverId = null } = $props();
  const endpointNames = { instance: 'Instance', guest_network: 'Guest network', gateway: 'Gateway', bridge: 'Bridge', external: 'External network' };
  const states = { ...routeStates, configured: 'Configured path', observed: 'Traffic observed', stale: 'Collection delayed' };
  let data = $state(null);
  let selected = $state(null);
  let error = $state('');
  let offset = $state(0);
  let busy = $state(false);
  let active;

  async function refresh(page = offset) {
    active?.abort();
    const request = new AbortController();
    active = request;
    busy = true;
    const query = new URLSearchParams({ kind, offset: page });
    for (const key of ['region', 'zone', 'site', 'role']) if (scope[key]) query.set(key, scope[key]);
    if (serverId) query.set('server_id', serverId);
    try {
      const result = await api('/api/monitor/installation/flows?' + query, observationOptions(request.signal));
      if (request.signal.aborted) return;
      data = result;
      offset = page;
      selected = result.rows.find(row => row.id === selected?.id) ?? null;
      error = '';
    } catch (failure) {
      if (!request.signal.aborted) error = failure.message;
    } finally {
      if (active === request) busy = false;
    }
  }

  function endpoint(value) {
    const role = endpointNames[value.kind] ? t(endpointNames[value.kind]) : installationRole(value.kind, t);
    if (value.outside_scope) return role + ' · ' + t('Outside selected location');
    return value.label ? role + ' · ' + value.label : role;
  }

  function rate(bytes) {
    return formatByteRate(Number.isFinite(bytes) && bytes >= 0 ? bytes / data.edge_bytes.window_seconds : null);
  }

  onMount(() => {
    void refresh();
    const timer = setInterval(() => { if (!busy) void refresh(); }, observationRefreshMs);
    return () => { clearInterval(timer); active?.abort(); };
  });
</script>

{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if data}
  {#if data.edge_bytes?.window_seconds > 0}
    <p>{t('Edge traffic')} · RX {rate(data.edge_bytes.rx_bytes)} ·
      TX {rate(data.edge_bytes.tx_bytes)}
      · {new Date(data.edge_bytes.observed_at * 1000).toLocaleString()}</p>
  {/if}
  {#if data.coverage !== 'complete'}
    <p class="muted">{t(data.coverage === 'partial' ? 'Some links have no observations.' : 'Connection data is unavailable.')}</p>
  {/if}
  <ul class="installation-paths">
    {#each data.rows as row (row.id)}
      <li><button type="button" class="secondary" aria-pressed={selected?.id === row.id} onclick={() => { selected = row; }}>
        {endpoint(row.source)} <span aria-hidden="true">{row.evidence === 'observed' ? '→' : '⇢'}</span> {endpoint(row.target)}
        <small>{row.protocol} · {t(states[row.evidence])}</small>
      </button></li>
    {:else}<li>{t('No matching paths')}</li>{/each}
  </ul>
  {#if selected}
    <div aria-live="polite">
      <strong>{endpoint(selected.source)} → {endpoint(selected.target)}</strong>
      <p>{t(states[selected.evidence])} · {selected.protocol}
        {#if selected.observed_at} · {new Date(selected.observed_at * 1000).toLocaleString()}{/if}
      </p>
    </div>
  {/if}
  {#if data.previous_offset != null || data.next_offset != null}
    <button class="secondary" type="button" disabled={data.previous_offset == null || busy}
      onclick={() => refresh(data.previous_offset)}>{t('Previous')}</button>
    <button class="secondary" type="button" disabled={data.next_offset == null || busy}
      onclick={() => refresh(data.next_offset)}>{t('Next')}</button>
  {/if}
{:else if !error}<p role="status">{t('Loading…')}</p>{/if}

<style>
  .installation-paths{list-style:none;padding:0;display:grid;gap:.45rem}
  .installation-paths button{width:100%;text-align:start;overflow-wrap:anywhere}
  small{display:block}
</style>
