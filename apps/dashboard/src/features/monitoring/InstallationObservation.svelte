<script>
  import { formatBytes, formatMetricNumber } from '../../shared/format/format-metrics.js';
  import { cpuUtilization } from '../../shared/charts/history-series.js';
  import { untrack } from 'svelte';

  let { api, t } = $props();
  let open = $state(false);
  let selected = $state('');
  let items = $state([]);
  let metrics = $state(null);
  let diagnostics = $state([]);
  let showDiagnostics = $state(false);
  let error = $state('');
  let auditAllowed = $state(false);
  let audit = $state(false);
  let selectedItem = $derived(items.find(item => item.id === selected));
  let values = $derived(metrics?.current);
  let usage = $derived(values && cpuUtilization(values, metrics?.previous_sample,
    values.sampled_at_ms - metrics?.previous_sample?.sampled_at_ms));
  const logMessages = {
    boot: 'Guest boot detected',
    kernel_panic: 'Kernel panic',
    filesystem_failure: 'Filesystem failure',
    provisioning_failure: 'Provisioning failure',
    service_failure: 'Service failed to start',
    suppressed: 'Source text withheld',
  };

  function clear() {
    metrics = null;
    diagnostics = [];
    error = '';
  }

  $effect(() => {
    if (!open) return;
    const cancellation = new AbortController();
    let timer;
    async function refresh() {
      try {
        const data = await api('/api/monitor/services', { cache: 'no-store', signal: cancellation.signal });
        if (cancellation.signal.aborted) return;
        const next = [
          ...data.hosts.map(id => ({ id, group: 'hosts', label: t('Host') })),
          ...data.services.map(service => ({ ...service, group: 'services', label: t(service.role === 'edge' ? 'Edge' : 'Master') })),
        ];
        if (JSON.stringify(items) !== JSON.stringify(next)) items = next;
        auditAllowed = data.audit;
        if (!auditAllowed && audit) {
          audit = false;
          clear();
        }
        if (!items.some(item => item.id === selected)) selected = items[0]?.id ?? '';
      } catch (failure) {
        if (!cancellation.signal.aborted) {
          const next = [];
          auditAllowed = false;
          clear();
          error = failure.message;
        }
      } finally {
        if (!cancellation.signal.aborted) timer = setTimeout(refresh, 30_000);
      }
    }
    untrack(() => { void refresh(); });
    return () => { cancellation.abort(); clearTimeout(timer); };
  });

  $effect(() => {
    const item = selectedItem;
    const readAudit = audit && auditAllowed;
    const readLogs = showDiagnostics && item?.logs;
    if (!open || (!item && !readAudit)) return;
    const controller = new AbortController();
    const path = item ? '/monitor/v1/' + item.group + '/' + encodeURIComponent(item.id) : null;
    const scopes = readAudit ? ['audit:read'] : ['metrics:read', ...(readLogs ? ['logs:read'] : [])];
    let expires = 0;
    let token;
    let timer;
    async function request(url, signal) {
      for (let attempt = 0; attempt < 2; attempt++) {
        if (!token || expires * 1000 - Date.now() < 20_000) {
          const grant = await api('/api/monitor-token', {
            method: 'POST', cache: 'no-store', signal, headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ scope_type: 'installation', scopes }),
          });
          token = grant.access_token;
          expires = grant.expires_at;
        }
        const response = await fetch(url, {
          credentials: 'omit', signal, cache: 'no-store', headers: { Authorization: 'Bearer ' + token },
        });
        if (response.ok) return response.json();
        if (response.status === 401 && attempt === 0) token = undefined;
        else throw new Error(t('Monitor query unavailable.'));
      }
    }
    async function refresh() {
      try {
        const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(15000)]);
        if (readAudit) {
          const result = await request('/monitor/v1/audit', signal);
          if (!controller.signal.aborted) diagnostics = result.items;
        } else {
          const snapshot = await request(path + '/metrics', signal);
          const logs = readLogs ? await request(path + '/logs', signal) : null;
          if (!controller.signal.aborted) {
            metrics = snapshot;
            diagnostics = logs?.items ?? [];
          }
        }
        if (!controller.signal.aborted) error = '';
      } catch (failure) {
        if (!controller.signal.aborted) {
          clear();
          error = failure.message;
        }
      } finally {
        if (!controller.signal.aborted) timer = setTimeout(refresh, readAudit || readLogs ? 30_000 : 5000);
      }
    }
    untrack(() => { clear(); void refresh(); });
    return () => { controller.abort(); clearTimeout(timer); };
  });
</script>

<details class="panel" bind:open>
  <summary class="panel-heading"><strong>{t('Installation observations')}</strong></summary>
  {#if open}
    <div class="create-form">
      {#if auditAllowed}<button class="secondary" type="button"
        onclick={() => audit = !audit}>{t(audit ? 'Show service observations' : 'Show audit history')}</button>{/if}
      {#if !audit && items.length}
        <label>{t('Host or service')}
          <select bind:value={selected}>
            {#each items as item (item.id)}<option value={item.id}>{item.label} · {item.host_id ?? item.id}</option>{/each}
          </select>
        </label>
        <dl>
          <div><dt>{t('CPU usage')}</dt><dd>{usage == null ? '—' : formatMetricNumber(usage) + '%'}</dd></div>
          {#if selectedItem?.group === 'hosts'}
            <div><dt>{t('Available memory')}</dt><dd>{formatBytes(values?.host_memory_available_bytes == null ? null : Number(values.host_memory_available_bytes))}</dd></div>
          {:else}
            <div><dt>{t('Restarts')}</dt><dd>{values?.service_errors ?? '—'}</dd></div>
          {/if}
        </dl>
        {#if selectedItem?.logs}
          <button type="button" class="secondary" onclick={() => showDiagnostics = !showDiagnostics}>
            {t(showDiagnostics ? 'Hide service diagnostics' : 'Show service diagnostics')}
          </button>
        {/if}
      {/if}
      {#if error}<p role="alert">{t(error)}</p>
      {:else if audit || showDiagnostics && selectedItem?.logs}
        {#if diagnostics.length}
          <ul>
            {#each diagnostics as row (row.id ?? row.event_id)}
              <li>{new Date(row.occurred_at_ms ?? row.observed_at_ms).toLocaleString()} ·
                {audit ? row.action.replaceAll('_', ' ') : t(logMessages[row.code] ?? 'Service diagnostic')}</li>
            {/each}
          </ul>
        {:else}<p role="status">{t('No matching observations.')}</p>{/if}
      {:else if !items.length}
        <p role="status">{t('No registered observation sources.')}</p>
      {/if}
    </div>
  {/if}
</details>
