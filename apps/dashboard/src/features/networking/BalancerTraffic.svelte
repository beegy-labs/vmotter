<script>
  import MetricStrip from '../../shared/ui/MetricStrip.svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  let { settings, trafficFailed, refreshedAt, t, api, ui, pool, loadBalancers, balancerPrivateHostname, balancerTraffic, selectedPool = $bindable() } = $props();
  import LoadBalancerHistory from './LoadBalancerHistory.svelte';
  import { formatBytes } from '../../shared/format/format-metrics.js';
  import { balancerName } from './balancer.js';
  let currentPool = $derived(pool ?? loadBalancers?.[0]);
  let hosts = $derived(currentPool ? [
    (currentPool.public ?? true) && currentPool.hostname, balancerPrivateHostname(currentPool)
  ].filter(Boolean) : []);
  let selectedHost = $state('');
  let endpoint = $derived(hosts.includes(selectedHost) ? selectedHost : hosts[0]);
  let monitorSample = $state(null);
  let monitorMode = $state(null);
  const updateTraffic = (mode, latest) => { monitorMode = mode; monitorSample = latest; };
  $effect(() => {
    void currentPool?.id;
    monitorMode = null;
    monitorSample = null;
  });
  let usesLegacy = $derived(!ui?.monitor_capabilities || monitorMode === 'legacy' || monitorMode === 'shadow');
  let sample = $derived(usesLegacy ? balancerTraffic?.endpoints?.[endpoint] : monitorSample);
</script>

<PageHeader><h1>{t(pageTitles['balancer-traffic'])}</h1>
  {#if currentPool}
    <label>{t('Load balancer name')}
      <select value={currentPool.hostname} onchange={e => selectedPool = e.currentTarget.value}>
        {#each loadBalancers as item (item.hostname)}<option value={item.hostname}>{balancerName(item.hostname)}</option>{/each}
      </select>
    </label>
  {/if}
</PageHeader>
{#if currentPool}
  <section class="panel">
    <div class="panel-heading">
      {#if usesLegacy}<label>{t('Endpoint')}
        <select class="endpoint-picker" value={endpoint} onchange={event => selectedHost = event.currentTarget.value}>
          {#each hosts as host}
            <option value={host}>{t(host === currentPool.hostname ? 'Public HTTPS' : 'Private HTTP')} · {host}</option>
          {/each}
        </select>
      </label>{:else}<strong>{t('All endpoints')}</strong>{/if}
      <button class="secondary" onclick={() => settings(currentPool.hostname)}>{t('View settings')}</button>
    </div>
    <div class="panel-heading">
      <h2>{t('HTTP traffic · last minute')}</h2>
      {#if refreshedAt && !trafficFailed}<small>{t('Last refreshed')} · {refreshedAt.toLocaleTimeString()}</small>{/if}
    </div>
    {#if usesLegacy && balancerTraffic?.truncated}<p role="status">{t('Partial sample')}</p>{/if}
    {#if !sample || (usesLegacy && trafficFailed)}
      <p role="status">{t(usesLegacy && trafficFailed ? 'Collection failed' : monitorMode === 'disabled' ? 'Load balancer history is not available.' : 'No endpoint sample')}</p>
    {/if}
    <MetricStrip inset>
      <div><dt>{t('Requests')}</dt><dd>{sample?.requests ?? '—'}</dd></div>
      <div><dt>{t('5xx responses')}</dt><dd>{sample?.errors_5xx ?? '—'}</dd></div>
      <div><dt>{t('Received bytes')}</dt><dd>{formatBytes(sample?.received_bytes)}</dd></div>
      <div><dt>{t('Sent bytes')}</dt><dd>{formatBytes(sample?.sent_bytes)}</dd></div>
    </MetricStrip>
    {#if currentPool.id}
      {#key currentPool.id}
        <LoadBalancerHistory monitorCapabilities={ui?.monitor_capabilities} {updateTraffic} windows={ui?.history_windows_hours} id={currentPool.id} {endpoint} {api} {t} expanded />
      {/key}
    {/if}
    {#if usesLegacy && hosts.length > 1}
    <div class="table-scroll"><table>
      <thead><tr><th>{t('Endpoint')}</th><th>{t('Requests')}</th><th>{t('5xx responses')}</th><th>RX</th><th>TX</th></tr></thead>
      <tbody>
        {#each hosts as host}
          {@const row = balancerTraffic?.endpoints?.[host]}
          <tr><th scope="row">{host}</th><td>{row?.requests ?? '—'}</td><td>{row?.errors_5xx ?? '—'}</td>
            <td>{formatBytes(row?.received_bytes)}</td><td>{formatBytes(row?.sent_bytes)}</td></tr>
        {/each}
      </tbody>
    </table></div>
    {/if}
  </section>
{:else if loadBalancers}<p class="empty muted">{t('No load balancers yet.')}</p>{/if}
<style>
  .panel-heading label { display:grid; gap:.5rem; width:min(100%,32rem); }
  .endpoint-picker { min-width:0; width:100%; text-overflow:ellipsis; }
</style>
