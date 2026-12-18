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
  {#if data.coverage === 'partial'}
    <p class="muted">{t(data.rows.some(row => row.evidence === 'configured')
      ? 'Configured paths do not confirm traffic.' : 'Some links have no observations.')}</p>
  {:else if data.coverage !== 'complete'}
    <p class="muted">{t('Connection data is unavailable.')}</p>
  {/if}
  <ul class="installation-paths">
    {#each data.rows as row (row.id)}
      <li>
        <button type="button" aria-expanded={selected?.id === row.id}
          onclick={() => { selected = selected?.id === row.id ? null : row; }}>
          <span class="route">{endpoint(row.source)} → {endpoint(row.target)}</span>
          <span>{row.protocol}</span>
          <span class:observed={row.evidence === 'observed'}>{t(states[row.evidence])}</span>
          <span aria-hidden="true">{selected?.id === row.id ? '−' : '+'}</span>
        </button>
        {#if selected?.id === row.id}
          <p class="muted">{row.observed_at ? t('Latest sample') + ' · ' + new Date(row.observed_at * 1000).toLocaleString() : t('No observation time')}</p>
        {/if}
      </li>
    {:else}<li>{t('No matching paths')}</li>{/each}
  </ul>
  {#if data.previous_offset != null || data.next_offset != null}
    <button class="secondary" type="button" disabled={data.previous_offset == null || busy}
      onclick={() => refresh(data.previous_offset)}>{t('Previous')}</button>
    <button class="secondary" type="button" disabled={data.next_offset == null || busy}
      onclick={() => refresh(data.next_offset)}>{t('Next')}</button>
  {/if}
{:else if !error}<p role="status">{t('Loading…')}</p>{/if}

<style>
  .installation-paths { container-type:inline-size; list-style:none; padding:0; margin:.75rem 0 0; }
  li { border-top:1px solid var(--line); }
  .installation-paths button {
    display:grid; grid-template-columns:minmax(0,1fr) 4.5rem 8.375rem 1.125rem;
    gap:.5rem; align-items:center; width:100%; text-align:start; padding:.75rem 0;
    border:0; border-radius:0; overflow-wrap:anywhere; white-space:normal;
  }
  button[aria-expanded=true],button:hover { background:var(--canvas); }
  .observed { color:var(--accent); font-weight:650; }
  li p { padding:.5rem 0; }
  @container (max-width:36rem) {
    .installation-paths button { grid-template-columns:4.5rem 1fr 1.125rem; }
    .route { grid-column:1/-1; }
  }
</style>
