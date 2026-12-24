<script>
  import { untrack } from 'svelte';
  import HistoryPeriod from '../../shared/charts/HistoryPeriod.svelte';
  import { createInstallationReader } from '../../shared/observability/monitor-client.js';
  import { observationOptions, observationRefreshMs, pollObservation } from '../../shared/observability/observation.js';
  import { onMount } from 'svelte';

  let { api, t } = $props();
  const sources = $state({ report: null, busy: false, error: null, denied: false });
  const { start } = untrack(() => pollObservation(sources, options => api('/api/monitor/services', options)));
  const readers = untrack(() => ({
    audit: createInstallationReader(api, ['audit:read']),
    metrics: createInstallationReader(api, ['metrics:read']),
    logs: createInstallationReader(api, ['metrics:read', 'logs:read']),
  }));
  onMount(start);

  let services = $derived(sources.report?.services ?? []);
  let selected = $state('');
  let selectedService = $derived(services.find(item => item.id === selected) ?? services[0]);
  let section = $state('service');
  let audit = $derived(section === 'audit' && sources.report?.audit === true);
  let hours = $state(1);
  let metricPage = $state(null);
  let logPage = $state(null);
  let queryKey = $derived((audit ? 'audit' : selectedService?.id) + '/' + hours);
  let metrics = $derived(metricPage?.key === queryKey ? metricPage.value : null);
  let records = $derived(logPage?.key === queryKey ? logPage.items : null);
  let failure = $state(null);
  const logMessages = {
    boot: 'Guest boot detected',
    kernel_panic: 'Kernel panic',
    filesystem_failure: 'Filesystem failure',
    provisioning_failure: 'Provisioning failure',
    service_failure: 'Service failed to start',
    suppressed: 'Source text withheld',
  };

  $effect(() => {
    const item = selectedService;
    const readAudit = audit;
    const key = queryKey;
    const period = hours;
    if (!item && !readAudit) return;
    const cancellation = new AbortController();
    const read = readAudit ? readers.audit : item.logs ? readers.logs : readers.metrics;
    const service = item ? 'services/' + encodeURIComponent(item.id) : '';
    let timer;
    metricPage = null;
    logPage = null;
    failure = null;

    async function load() {
      const options = observationOptions(cancellation.signal);
      try {
        if (!readAudit) {
          const snapshot = await read(service + '/metrics', options);
          if (!cancellation.signal.aborted) metricPage = { key, value: snapshot.current };
        }
        if (readAudit || item.logs) {
          const path = readAudit ? 'audit' : service + '/logs';
          const result = await read(path + '?hours=' + period, observationOptions(cancellation.signal));
          if (!cancellation.signal.aborted) logPage = { key, items: result.items };
        }
        if (!cancellation.signal.aborted) failure = null;
      } catch (error) {
        if (!cancellation.signal.aborted) {
          if ([401, 403].includes(error.status)) { metricPage = null; logPage = null; }
          failure = error;
        }
      } finally {
        if (!cancellation.signal.aborted) timer = setTimeout(load, observationRefreshMs);
      }
    }
    void load();
    return () => { cancellation.abort(); clearTimeout(timer); };
  });
</script>

<section class="panel">
  <div class="panel-heading">
    <h2>{t(audit ? 'Audit history' : 'Service diagnostics')}</h2>
    {#if sources.report?.audit}
      <div class="action-list" role="group" aria-label={t('Service logs and audit')}>
        <button type="button" class="secondary" aria-pressed={!audit} onclick={() => section = 'service'}>{t('Service diagnostics')}</button>
        <button type="button" class="secondary" aria-pressed={audit} onclick={() => section = 'audit'}>{t('Audit history')}</button>
      </div>
    {/if}
  </div>
  {#if sources.error}
    <p class="status" role="alert">{t(sources.error.message)}</p>
  {/if}
  {#if selectedService || audit}
    <div class="filters">
      {#if !audit}
        <label>{t('Service')}
          <select value={selectedService.id} onchange={event => selected = event.currentTarget.value}>
            {#each services as item (item.id)}
              <option value={item.id}>{t(item.role === 'edge' ? 'Edge' : 'Master')} · {item.host_id ?? item.id}</option>
            {/each}
          </select>
        </label>
      {/if}
      {#if audit || selectedService?.logs}<HistoryPeriod {t} windows={[1, 6, 24]} bind:hours />{/if}
    </div>
    {#if !audit && metrics}
      <p class="status muted">{t('Restarts')} · <strong>{metrics.service_errors ?? '—'}</strong>
        {#if metrics.sampled_at_ms} · {t('Latest sample')} · {new Date(metrics.sampled_at_ms).toLocaleString()}{/if}</p>
    {/if}
    {#if failure}<p class="status" role="status">{t(failure.message)}</p>{/if}
    {#if records?.length}
      <div class="table-scroll">
        <table class="admin-table">
          <thead><tr><th scope="col">{t('Time')}</th><th scope="col">{t(audit ? 'Action' : 'Diagnostic')}</th></tr></thead>
          <tbody>
            {#each records as row (row.id ?? row.event_id)}
              {@const date = new Date(row.occurred_at_ms ?? row.observed_at_ms)}
              <tr><td><time datetime={date.toISOString()}>{date.toLocaleString()}</time></td>
                <td>{audit ? row.action.replaceAll('_', ' ') : t(logMessages[row.code] ?? 'Service diagnostic')}</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if !failure}
      <p class="status muted" role="status">
        {t(records ? 'No matching observations.' : audit || selectedService?.logs ? 'Loading…' : 'You do not have permission to view this resource.')}
      </p>
    {/if}
  {:else if !sources.error}
    <p class="status muted" role="status">{t(sources.report ? 'No registered observation sources.' : 'Loading…')}</p>
  {/if}
</section>

<style>
  .filters { display: flex; align-items: end; flex-wrap: wrap; gap: .75rem; padding: .85rem 1rem; }
  .filters label { flex: 1 1 13rem; max-width: 20rem; }
  .status { padding: .65rem 1rem; margin: 0; }
  [aria-pressed=true] { background: #edf7f3; border-color: var(--accent); color: var(--accent); }
  td { overflow-wrap: anywhere; }
</style>
