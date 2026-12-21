<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  let { t, api, ui, pool, loadBalancers, balancerPrivateHostname, balancerTraffic, busy, domainSettings, editBalancer, deleteBalancer, refreshLoadBalancers, balancerGuests, selectedPool = $bindable() } = $props();
  import LoadBalancerHistory from './LoadBalancerHistory.svelte';
  import { formatBytes } from '../../shared/format/format-metrics.js';
  import { balancerName } from './balancer.js';
</script>

{#if pool}
  {@const privateHost = balancerPrivateHostname(pool)}
  <PageHeader><h1>{balancerName(pool.hostname)}</h1>
    <button class="secondary" onclick={() => { selectedPool = ''; }}>{t('Back to load balancers')}</button>
  </PageHeader>
  <section class="panel">
    <div class="panel-heading"><h2>{t('Load balancer configuration')}</h2><button class="secondary" onclick={refreshLoadBalancers}>{t('Refresh')}</button></div>
      <div class="table-scroll"><table>
        <thead><tr><th>{t('Endpoint')}</th><th>{t('Targets')}</th><th>{t('HTTP traffic · last minute')}</th><th>{t('Actions')}</th></tr></thead>
        <tbody>


            <tr>
              <td>
                {#if privateHost}
                  <small>{t('Private HTTP')} <a href={`http://${privateHost}/`}>{privateHost}</a></small>
                {/if}
                {#if pool.public ?? true}<small>{t('Public HTTPS')} <a href={`https://${pool.hostname}/`}>{pool.hostname}</a></small>{/if}
              </td>
              <td>
                {#each pool.targets as target (target.vm)}
                  {@const guest = balancerGuests.find((job) => job.result.id === target.vm)}
                  {#if guest}
                    <strong>{guest.name}</strong>
                    <small>{guest.private_ip ?? t('Waiting for DHCP')} · TCP {target.port}</small>
                  {/if}
                {:else}<small>{t('No targets')}</small>{/each}
                {#if pool.unavailable_targets}<small>{t('{count} targets need replacement.', { count: pool.unavailable_targets })}</small>{/if}
              </td>
              <td>
                {#each [[pool.public ?? true, pool.hostname, 'Public HTTPS'], [Boolean(privateHost), privateHost, 'Private HTTP']] as [enabled, endpoint, label] (label)}
                  {#if enabled}
                    {@const traffic = balancerTraffic?.endpoints?.[endpoint]}
                    <small>{t(label)} · {traffic ? `${traffic.requests} ${t('Requests')} · ${traffic.errors_5xx} × 5xx` : '—'}</small>
                    {#if traffic}
                      <small>RX {formatBytes(traffic.received_bytes)} · TX {formatBytes(traffic.sent_bytes)}</small>
                    {/if}
                  {/if}
                {/each}
                {#if balancerTraffic?.truncated}<small>{t('Partial sample')}</small>{/if}
              </td>
              <td>
                <button class="secondary" type="button" disabled={busy} onclick={() => editBalancer(pool)}>{t('Edit')}</button>
                <button class="secondary danger-text" type="button" disabled={busy} onclick={() => deleteBalancer(pool.hostname)}>{t('Remove')}</button>
              </td>
            </tr>
        </tbody>
      </table></div>
    {#if pool.id}<LoadBalancerHistory monitorCapabilities={ui?.monitor_capabilities} windows={ui?.history_windows_hours} id={pool.id} {api} {t} />{/if}
  </section>
{:else}
<PageHeader>
  <div><h1>{t('Load balancers')}</h1><p class="muted">{t('Distribute HTTPS traffic across multiple VMs.')}</p></div>
  <button class="primary" type="button" onclick={() => editBalancer()} disabled={busy || (!domainSettings?.cloudflare_zone && !domainSettings?.private_load_balancers) || !loadBalancers}>{t('Create load balancer')}</button>
</PageHeader>
{#if !domainSettings?.cloudflare_zone && !domainSettings?.private_load_balancers}
  <p class="muted">{t('Configure a load balancer domain in the infrastructure dashboard.')}</p>
{/if}
{#if (domainSettings?.cloudflare_zone || domainSettings?.private_load_balancers) && loadBalancers}
  <section class="panel">
    <div class="panel-heading">
      <h2>{t('Configured load balancers')}</h2>
      <button class="secondary" type="button" onclick={refreshLoadBalancers}>{t('Refresh status')}</button>
    </div>
    <div class="table-scroll">
      <table>
        <thead><tr>
          <th>{t('Load balancer name')}</th><th>{t('Endpoint')}</th>
          <th>{t('Targets')} · DHCP</th><th>{t('Actions')}</th>
        </tr></thead>
        <tbody>
          {#each loadBalancers as item (item.hostname)}
            {@const count = item.targets.filter(target => balancerGuests.some(job => job.result.id === target.vm && job.private_ip)).length}
            <tr>
              <td><button class="text-button" onclick={() => { selectedPool = item.hostname; }}>{balancerName(item.hostname)}</button></td>
              <td>
                {#if item.public ?? true}<small>{t('Public HTTPS')} · {item.hostname}</small>{/if}
                {#if balancerPrivateHostname(item)}<small>{t('Private HTTP')} · {balancerPrivateHostname(item)}</small>{/if}
              </td>
              <td><span class="pill status-pill" class:green={count > 0 && count === item.targets.length}>{count} / {item.targets.length}</span></td>
              <td><div class="action-list">
                <button class="secondary" disabled={busy} onclick={() => editBalancer(item)}>{t('Edit')}</button>
                <button class="secondary danger-text" disabled={busy} onclick={() => deleteBalancer(item.hostname)}>{t('Remove')}</button>
              </div></td>
            </tr>
          {:else}
            <tr><td colspan="4" class="empty muted">{t('No load balancers yet.')}</td></tr>
          {/each}
        </tbody>
      </table>
    </div>
  </section>
{/if}
{/if}
