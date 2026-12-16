<script>
  let { t, api, ui, pool, loadBalancers, balancerPrivateHostname, balancerTraffic, selectedPool = $bindable() } = $props();
  import LoadBalancerHistory from './LoadBalancerHistory.svelte';
  import { formatBytes } from '../../shared/format/format-metrics.js';
  import { balancerName } from './balancer.js';
  let currentPool = $derived(pool ?? loadBalancers?.[0]);
</script>

<header class="page-title"><h1>{t('Load balancer traffic')}</h1>
  {#if currentPool}
    <label>{t('Load balancer name')}
      <select value={currentPool.hostname} onchange={e => selectedPool = e.currentTarget.value}>
        {#each loadBalancers as item (item.hostname)}<option value={item.hostname}>{balancerName(item.hostname)}</option>{/each}
      </select>
    </label>
  {/if}
</header>
{#if currentPool}
  {@const privateHost = balancerPrivateHostname(currentPool)}
  <section class="panel">
    <div class="panel-heading"><h2>{t('HTTP traffic · last minute')}</h2>
      {#if balancerTraffic?.truncated}<small>{t('Partial sample')}</small>{/if}
    </div>
    <div class="table-scroll"><table>
      <thead><tr><th>{t('Endpoint')}</th><th>{t('Requests')}</th><th>5xx</th><th>RX</th><th>TX</th></tr></thead>
      <tbody>
        {#each [(currentPool.public ?? true) && currentPool.hostname, privateHost].filter(Boolean) as host}
          {@const sample = balancerTraffic?.endpoints?.[host]}
          <tr><td>{host}</td><td>{sample?.requests ?? '—'}</td><td>{sample?.errors_5xx ?? '—'}</td>
            <td>{sample ? formatBytes(sample.received_bytes) : '—'}</td><td>{sample ? formatBytes(sample.sent_bytes) : '—'}</td></tr>
        {/each}
      </tbody>
    </table></div>
    {#if currentPool.id}{#key currentPool.id}<LoadBalancerHistory windows={ui?.history_windows_hours} id={currentPool.id} {api} {t} expanded />{/key}{/if}
  </section>
{:else if loadBalancers}<p class="empty muted">{t('No load balancers yet.')}</p>{/if}
