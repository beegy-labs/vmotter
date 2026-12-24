<script>
  import MetricStrip from '../../shared/ui/MetricStrip.svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  let { settings, t, api, ui, pool, loadBalancers, selectedPool = $bindable() } = $props();
  import LoadBalancerHistory from './LoadBalancerHistory.svelte';
  import { formatBytes } from '../../shared/format/format-metrics.js';
  import { balancerName } from './balancer.js';
  let currentPool = $derived(pool ?? loadBalancers?.[0]);
  let sample = $state(null);
  let mode = $state(null);
  const updateTraffic = (source, latest) => { mode = source; sample = latest; };
  $effect.pre(() => {
    void currentPool?.id;
    mode = null;
    sample = null;
  });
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
      <strong>{t('All endpoints')}</strong>
      <button class="secondary" onclick={() => settings(currentPool.hostname)}>{t('View settings')}</button>
    </div>
    <div class="panel-heading">
      <h2>{t('Latest stored traffic minute')}</h2>
      {#if sample}<small>{t('Sample time')} · {new Date(sample.window_start * 1000).toLocaleString()}</small>{/if}
    </div>
    {#if !sample}
      <p role="status">{t(mode === 'disabled' ? 'Load balancer history is not available.' : 'No endpoint sample')}</p>
    {/if}
    <MetricStrip inset>
      <div><dt>{t('Requests')}</dt><dd>{sample?.requests ?? '—'}</dd></div>
      <div><dt>{t('5xx responses')}</dt><dd>{sample?.errors_5xx ?? '—'}</dd></div>
      <div><dt>{t('Received bytes')}</dt><dd>{formatBytes(sample?.received_bytes)}</dd></div>
      <div><dt>{t('Sent bytes')}</dt><dd>{formatBytes(sample?.sent_bytes)}</dd></div>
    </MetricStrip>
    {#if currentPool.id}
      {#key currentPool.id}
        <LoadBalancerHistory monitorCapabilities={ui?.monitor_capabilities} {updateTraffic} windows={ui?.history_windows_hours} id={currentPool.id} {api} {t} expanded />
      {/key}
    {/if}
  </section>
{:else if loadBalancers}<p class="empty muted">{t('No load balancers yet.')}</p>{/if}
