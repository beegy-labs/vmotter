<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  import { onMount } from 'svelte';
  let { api, t } = $props();
  let report = $state(null);
  let selected = $state('');
  let error = $state('');
  let loading = $state(false);
  let attempted = $state(false);
  let route = $derived(report?.hosts.find((host) => host.hostname === selected));
  let controller;

  const routeLabels = {
    missing: 'No HTTPRoute',
    awaiting_acceptance: 'Awaiting route acceptance',
    unresolved_references: 'Service reference unresolved',
    conflicting: 'Multiple routes claim this hostname',
    accepted: 'Route accepted'
  };
  const edgeLabels = {
    unconfirmed: 'Awaiting Edge confirmation',
    expired: 'Edge policy expired',
    targets_changed: 'Worker targets changed',
    applied: 'Current targets applied'
  };

  async function refresh() {
    controller?.abort();
    const request = new AbortController();
    controller = request;
    loading = true;
    error = '';
    try {
      const current = await api('/api/kubernetes/connectivity', {
        cache: 'no-store',
        signal: request.signal
      });
      if (request.signal.aborted) return;
      report = current;
      if (!current.hosts.some((host) => host.hostname === selected)) selected = '';
    } catch (failure) {
      if (!request.signal.aborted) error = failure.message;
    } finally {
      if (!request.signal.aborted) {
        attempted = true;
        loading = false;
      }
    }
  }

  onMount(() => {
    void refresh();
    return () => controller?.abort();
  });
</script>

<PageHeader>
  <div><h1>{t(pageTitles['connectivity'])}</h1></div>
  <button class="secondary" onclick={refresh} disabled={loading}>{t('Refresh')}</button>
</PageHeader>

{#if error}
  <p class="error" role="alert">{t(error)}</p>
{/if}
{#if report}
  <section class="panel" aria-label={t('Project hostnames')}>
    <div class="panel-heading">
      <h2>{t('Project hostnames')}</h2>
      <small class="muted">{t('Last checked')} · {new Date(report.observed_at * 1000).toLocaleString()}</small>
    </div>
    <div class="table-scroll"><table>
      <thead><tr>
        <th scope="col">{t('Hostname')}</th>
        <th scope="col">HTTPRoute</th>
        <th scope="col">{t('Ready endpoints')}</th>
        <th scope="col">Edge</th>
      </tr></thead>
      <tbody>
        {#each report.hosts as host (host.hostname)}
          <tr>
            <td><button type="button" class="text-button" aria-pressed={selected === host.hostname}
                onclick={() => { selected = selected === host.hostname ? '' : host.hostname; }}>{host.hostname}</button></td>
            <td>{t(routeLabels[host.route_state])}</td>
            <td>{host.ready_endpoints ?? '—'}</td>
            <td>{t(host.manual_override ? 'Manual rule takes precedence' : edgeLabels[host.edge])}</td>
          </tr>
        {/each}
      </tbody>
    </table></div>
  </section>

  {#if route}
    <section class="panel" aria-label={route.hostname}>
      <div class="panel-heading">
        <h2>{route.hostname}</h2>
        <a href={`https://${route.hostname}/`} target="_blank" rel="noopener noreferrer">{t('Open HTTPS in a new tab')}</a>
      </div>
      <dl class="detail-list vm-properties">
        <div><dt>HTTPRoute</dt><dd>{t(routeLabels[route.route_state])}</dd>{#if route.route}<small>{route.route}</small>{/if}</div>
        <div><dt>{t('Ready endpoints')}</dt><dd>{route.ready_endpoints ?? t('Unverified')}</dd></div>
        {#if route.backend_service}
          <div><dt>{t('Backend Service')}</dt><dd>{route.backend_service} · TCP {route.backend_port}</dd></div>
        {:else if route.route && route.backend_supported === false}
          <div><dt>{t('Backend Service')}</dt><dd>{t('Unsupported HTTPRoute backend')}</dd></div>
        {/if}
        {#if route.gateway_programmed !== undefined}
          <div><dt>Gateway Programmed</dt><dd>{t(route.gateway_programmed ? 'Verified' : 'Not ready')}</dd></div>
        {/if}
        <div><dt>{t('Gateway NodePort')}</dt><dd>{t(route.node_port_ready ? 'Verified' : 'Not ready')}</dd></div>
        <div><dt>{t('Eligible worker targets')}</dt><dd>{route.worker_targets}</dd></div>
        <div><dt>Edge</dt><dd>{t(route.manual_override ? 'Manual rule takes precedence' : edgeLabels[route.edge])}</dd></div>
        <div><dt>{t('Managed DNS')}</dt><dd>{t(route.dns == null ? 'Not configured' : route.dns ? 'Published' : 'Unconfirmed')}</dd></div>
      </dl>
    </section>
  {/if}
{:else if !attempted}
  <p role="status">{t('Checking connectivity…')}</p>
{/if}
