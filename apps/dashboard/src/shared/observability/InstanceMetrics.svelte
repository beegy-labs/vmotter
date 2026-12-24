<script>
  import MetricPicker from '../charts/MetricPicker.svelte';
  import SampleDetails from '../charts/SampleDetails.svelte';
  import HistoryPeriod from '../charts/HistoryPeriod.svelte';
  import { createMonitorClient, monitorHistoryPoints, monitorHistoryValue } from './monitor-client.js';
  import { onMount, untrack } from 'svelte';
  import { formatBytes, formatMetricNumber } from '../format/format-metrics.js';
  import HistoryChart from '../charts/HistoryChart.svelte';
  import { legacyHistoryWindows, counterRate, cpuUtilization, instancePlotGap } from '../charts/history-series.js';
  let { id, api, t, monitorCapabilities = false, windows = legacyHistoryWindows, standalone = false, showHeading = !standalone } = $props();
  let current = $state(null);
  let rates = $state({});
  const intervalKey = 'vmotter.instanceMetrics.intervalSeconds';
  let sampleInterval = $state(5);
  let intervalDraft = $state(5);
  let rescheduleLive;
  let historyDisabled = $state(false);
  let historyHours = $state(untrack(() => windows[0]));
  let historyMetric = $state('cpu');
  let historyEnd = $state(0);
  let currentMode = $state(null);
  let dataRevision = $state(0);
  let canReadLogs = $state(false);
  let canReadEvents = $state(false);
  let eventsOpen = $state(false);
  let events = $state([]);
  let eventError = $state('');
  let canReadRawLogs = $state(false);
  let rawRows = $state([]);
  let rawVisible = $state(false);
  let logsOpen = $state(false);
  let logRows = $state([]);
  let logError = $state('');
  let logLoading = $state(false);
  const logLabels = {
    boot: 'Guest boot detected',
    kernel_panic: 'Kernel panic',
    filesystem_failure: 'Guest filesystem failure',
    provisioning_failure: 'Guest provisioning failure',
    service_failure: 'Guest service failed to start',
    suppressed: 'Console text withheld',
  };
  let loadedHistoryHours = $state(untrack(() => windows[0]));
  let historyLoading = $state(false);
  let historyRows = $state(null);
  let historyStatus = $state('');
  let cpuPercent = $state(null);
  let waiting = $state(true);
  let unavailable = $state(false);
  const counters = [
    ['network_rx_bytes', 'Network RX'],
    ['network_tx_bytes', 'Network TX'],
    ['disk_read_bytes', 'Disk read'],
    ['disk_write_bytes', 'Disk write'],
    ['disk_read_requests', 'Read operations', true],
    ['disk_write_requests', 'Write operations', true],
  ];

  function saveInterval() {
    if (!Number.isInteger(intervalDraft) || intervalDraft < 1 || intervalDraft > 60) {
      intervalDraft = sampleInterval;
      return;
    }
    sampleInterval = intervalDraft;
    try { localStorage.setItem(intervalKey, String(sampleInterval)); } catch {}
    rescheduleLive?.();
  }

  const component = new AbortController();
  const client = untrack(() => createMonitorClient(api, id, monitorCapabilities, (reload) => {
    if (reload) dataRevision++;
    current = null;
    cpuPercent = null;
    rates = {};
    historyRows = null;
    historyEnd = 0;
    logRows = [];
    canReadLogs = false;
    canReadEvents = false;
    eventsOpen = false;
    events = [];
    eventError = '';
    canReadRawLogs = false;
    rawRows = [];
    rawVisible = false;
    logsOpen = false;
    historyDisabled = false;
    unavailable = true;
    waiting = true;
  }, component.signal));

  onMount(() => {
    try {
      const saved = Number(localStorage.getItem(intervalKey));
      if (Number.isInteger(saved) && saved >= 1 && saved <= 60) sampleInterval = intervalDraft = saved;
    } catch {}
    const cancellation = component;
    let timer;
    let requesting = false;
    let started = 0;
    function schedule() {
      clearTimeout(timer);
      if (!requesting && !cancellation.signal.aborted) {
        const delay = Math.max(250, sampleInterval * 1000 - (performance.now() - started));
        timer = setTimeout(refresh, delay);
      }
    }
    rescheduleLive = schedule;
    let refreshingPolicy = false;
    async function refreshPolicy() {
      if (refreshingPolicy) return;
      refreshingPolicy = true;
      try {
        const policy = await client.capabilities(true);
        if (!cancellation.signal.aborted) {
          canReadLogs = policy.features.logs === 'monitor';
          canReadEvents = policy.features.events === 'monitor';
          canReadRawLogs = policy.features.raw_logs === 'monitor';
        }
      } catch {} finally { refreshingPolicy = false; }
    }
    if (monitorCapabilities) void refreshPolicy();
    const policyTimer = monitorCapabilities && setInterval(refreshPolicy, 5_000);
    async function refresh() {
      requesting = true;
      started = performance.now();
      try {
        const { mode, data } = await client.read('metrics', undefined, {
          signal: AbortSignal.any([cancellation.signal, AbortSignal.timeout(15000)]),
          cache: 'no-store',
        });
        if (cancellation.signal.aborted) return;
        currentMode = mode;
        if (mode === 'disabled' || data === null) {
          current = null;
          cpuPercent = null;
          rates = {};
          unavailable = mode === 'disabled';
          return;
        }
        const { previous_sample: baseline, ...sample } = data;
        const elapsed = sample.sampled_at_ms - baseline?.sampled_at_ms;
        waiting = !(elapsed > 0 && elapsed <= instancePlotGap);
        unavailable = sample.stale || (sample.cpu_time_ns == null && counters.every(([key]) => sample[key] == null));
        cpuPercent = cpuUtilization(sample, baseline, elapsed, instancePlotGap);
        rates = Object.fromEntries(counters.map(([key]) => [
          key, counterRate(sample[key], baseline?.[key], elapsed, instancePlotGap)
        ]));
        current = sample;
      } catch {
        if (cancellation.signal.aborted) return;
        unavailable = true;
      } finally {
        requesting = false;
        schedule();
      }
    }
    void refresh();
    return () => {
      cancellation.abort();
      clearTimeout(timer);
      clearInterval(policyTimer);
      rescheduleLive = undefined;
    };
  });

  $effect(() => {
    const hours = historyHours;
    const revision = dataRevision;
    if (!hours) {
      historyLoading = false;
      historyStatus = 'Instance history is not enabled.';
      return;
    }
    const cancellation = new AbortController();
    historyLoading = untrack(() => !historyRows);
    historyStatus = '';
    let timer;
    async function refreshHistory() {
      try {
        const { mode, data } = await client.read('history', hours, {
          cache: 'no-store',
          signal: AbortSignal.any([cancellation.signal, AbortSignal.timeout(15000)])
        });
        if (cancellation.signal.aborted || revision !== dataRevision) return;
        historyDisabled = mode === 'disabled';
        historyEnd = Date.now();
        loadedHistoryHours = hours;
        historyRows = historyDisabled ? [] : data.points;
        if (!historyRows.some(row => row.coverage_ms > 0)) historyRows = [];
        historyStatus = historyDisabled ? 'Instance history is not enabled.' : '';
      } catch (error) {
        if (cancellation.signal.aborted) return;
        historyStatus = error.message;
      } finally {
        if (!cancellation.signal.aborted) historyLoading = false;
      }
      if (!cancellation.signal.aborted) timer = setTimeout(refreshHistory, 30000);
    }
    untrack(() => { void refreshHistory(); });
    return () => {
      cancellation.abort();
      clearTimeout(timer);
    };
  });

  $effect(() => {
    if (!logsOpen || !canReadLogs) return;
    const cancellation = new AbortController();
    let timer;
    async function loadLogs() {
      logLoading = true;
      try {
        const result = await client.read('logs', undefined, {
          cache: 'no-store', signal: AbortSignal.any([cancellation.signal, AbortSignal.timeout(10_000)]),
        });
        if (cancellation.signal.aborted) return;
        logRows = result.data?.items ?? [];
        logError = '';
      } catch (error) {
        if (!cancellation.signal.aborted) logError = error.message;
      } finally {
        if (!cancellation.signal.aborted) {
          logLoading = false;
          timer = setTimeout(loadLogs, 30_000);
        }
      }
    }
    untrack(() => { void loadLogs(); });
    return () => {
      cancellation.abort();
      clearTimeout(timer);
    };
  });

  $effect(() => {
    if (!eventsOpen || !canReadEvents) return;
    const cancellation = new AbortController();
    let timer;
    eventError = '';
    async function load() {
      try {
        const { data } = await client.read('events', 1, {
          cache: 'no-store', signal: AbortSignal.any([cancellation.signal, AbortSignal.timeout(10_000)]),
        });
        if (cancellation.signal.aborted) return;
        events = data?.items ?? [];
        eventError = '';
      } catch (error) {
        if (!cancellation.signal.aborted) eventError = error.message;
      } finally {
        if (!cancellation.signal.aborted) timer = setTimeout(load, 30_000);
      }
    }
    untrack(() => { void load(); });
    return () => { cancellation.abort(); clearTimeout(timer); };
  });

  async function showRawLogs(exportFile = false) {
    try {
      const result = await client.read('raw_logs', undefined, {
        cache: 'no-store', signal: AbortSignal.timeout(15000), export: exportFile,
      });
      if (!logsOpen || component.signal.aborted || !canReadRawLogs || !result.data) return;
      if (!exportFile) {
        rawRows = result.data.items;
        rawVisible = true;
      } else {
        const url = URL.createObjectURL(new Blob([JSON.stringify(result.data, null, 2)], { type: 'application/json' }));
        const link = document.createElement('a');
        link.href = url;
        link.download = 'vmotter-console-logs.json';
        link.click();
        URL.revokeObjectURL(url);
      }
      logError = '';
    } catch (error) {
      if (!component.signal.aborted) logError = error.message;
    }
  }

  function liveValue(key, operations) {
    if (key === 'cpu') return cpuPercent == null ? '—' : formatMetricNumber(cpuPercent) + '%';
    return rates[key] == null ? '—' : format(rates[key], operations) + '/s';
  }

  function format(value, operations) {
    if (value == null) return '—';
    return operations ? formatMetricNumber(value) : formatBytes(value);
  }
</script>

<section class="instance-metrics" class:panel={standalone} aria-label={t('Instance metrics')}>
  {#if showHeading}<h3>{t('Instance metrics')}</h3>{/if}
  {#if currentMode === 'disabled'}
    <p class="muted" role="status">{t('Instance metrics are unavailable.')}</p>
  {:else if unavailable || !current}
    <p class="muted" role="status">
      {t(unavailable ? (current ? 'Showing the last available sample.' : 'Instance metrics are temporarily unavailable.') : (currentMode === 'monitor' ? 'No samples in this period.' : 'Reading instance metrics…'))}
    </p>
  {/if}
  {#if current?.sampled_at_ms}
    <small>{t('Latest sample')} · {new Date(current.sampled_at_ms).toLocaleString()}</small>
  {/if}
  {#if current && !unavailable && waiting}
    <small role="status">{t('Waiting for the next sample.')}</small>
  {/if}
  <MetricPicker label={t('History metric')} bind:selected={historyMetric}
    items={[['cpu', 'CPU usage'], ...counters].map(([key, name, operations]) => ({
      key, label: t(name), value: liveValue(key, operations)
    }))} />
  <div class="history-filters">
    <div class="filter-row">
      {#if historyHours && !historyDisabled}
        <HistoryPeriod {t} {windows} bind:hours={historyHours} />
      {/if}
      <label class="interval">
        {t('Latest sample refresh interval (seconds)')}
        <input type="number" min="1" max="60" step="1" bind:value={intervalDraft}
          onchange={saveInterval} aria-describedby={intervalKey + '-' + id} />
      </label>
    </div>
    <small id={intervalKey + '-' + id}>{t('Latest samples and history are read from Monitor. History refreshes every 30 seconds.')}</small>
    {#if historyLoading}
      <p role="status">{t('Loading history…')}</p>
    {:else if historyStatus}
      <p role="status">{t(historyStatus)}</p>
    {/if}
    {#if historyRows?.length === 0 && !historyLoading && !historyStatus}
      <p role="status">{t('No samples in this period.')}</p>
    {/if}
    {#if historyRows?.length}
      {@const metric = counters.find(([key]) => key === historyMetric)}
      {@const label = t(metric?.[1] ?? 'CPU usage')}
      {@const latest = historyRows.findLast(row => row.coverage_ms > 0).time_ms}
      {@const historyPoints = monitorHistoryPoints(historyRows, historyMetric)}
      <div class="chart-title">
        <strong>{label} · {historyMetric === 'cpu' ? '%' : t('Per second')}</strong>
        <small>{t('Usage history')} · {t('Latest sample')} · <time datetime={new Date(latest).toISOString()}>{new Date(latest).toLocaleString()}</time></small>
      </div>
      {#if historyEnd - latest > instancePlotGap}
        <p class="muted" role="status">{t('Recent samples are missing.')}</p>
      {/if}
      {#key historyMetric}
        <HistoryChart points={historyPoints} hours={loadedHistoryHours}
          end={Math.max(historyEnd, latest)} {label} {t} maximumGap={instancePlotGap}
          format={(value) => historyMetric === 'cpu' ? formatMetricNumber(value) + '%' : format(value, metric?.[2]) + '/s'} />
      {/key}
      <SampleDetails {t} count={historyRows.length}>
        <table>
        <thead><tr>
          <th scope="col">{t('Sample time')}</th>
          {#each counters as [, label]}<th scope="col">{t(label)} / s</th>{/each}
        </tr></thead>
        <tbody>
          {#each historyRows.slice(-12).reverse() as sample (sample.time_ms)}
            <tr>
              <th scope="row">{new Date(sample.time_ms).toLocaleString()}</th>
              {#each counters as [key, , operations]}
                <td>{format(monitorHistoryValue(sample, key), operations)}</td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
      </SampleDetails>

    {/if}
  </div>
  <details>
    <summary>{t('Total')} · {t('Per second')}</summary>
    {@render countersTable()}
  </details>
  {#if canReadEvents}
    <details bind:open={eventsOpen}>
      <summary>{t('Instance events')}</summary>
      {#if eventError}<p role="alert">{t(eventError)}</p>
      {:else if events.length}
        <ul>
          {#each events as entry (entry.id)}
            <li><time datetime={new Date(entry.occurred_at_ms).toISOString()}>{new Date(entry.occurred_at_ms).toLocaleString()}</time>
              {t(entry.action)}</li>
          {/each}
        </ul>
      {:else if eventsOpen}<p>{t('No events in the last hour.')}</p>{/if}
    </details>
  {/if}
  {#if canReadLogs}
    <button type="button" class="secondary" aria-expanded={logsOpen} onclick={() => { logsOpen = !logsOpen; rawRows = []; rawVisible = false; }}>
      {t(logsOpen ? 'Hide console diagnostics' : 'Show console diagnostics')}
    </button>
    {#if logsOpen}
      {#if canReadRawLogs}
        <button type="button" class="secondary" onclick={() => showRawLogs()}>{t('View console text')}</button>
        <button type="button" class="secondary" onclick={() => showRawLogs(true)}>{t('Export console text')}</button>
      {/if}
      {#if rawVisible}
        <pre>{rawRows.map(row => row.text ?? t(logLabels[row.code] ?? 'Console diagnostic')).join('\n')}</pre>
      {/if}
      {#if logError}<p role="alert">{t(logError)}</p>
      {:else if logLoading && !logRows.length}<p role="status">{t('Reading console diagnostics…')}</p>
      {:else if !logRows.length}<p>{t('No console diagnostics in the last hour.')}</p>{/if}
      {#if logRows.length}
        <ul>
          {#each logRows as row (row.event_id)}
            <li><time datetime={new Date(row.observed_at_ms).toISOString()}>{new Date(row.observed_at_ms).toLocaleString()}</time>
              {t(logLabels[row.code] ?? 'Console diagnostic')}</li>
          {/each}
        </ul>
      {/if}
    {/if}
  {/if}

</section>

{#snippet countersTable()}
  <div class="table-scroll"><table>
    <thead><tr><th>{t('Metric')}</th><th class="numeric">{t('Total')}</th><th class="numeric">{t('Per second')}</th></tr></thead>
    <tbody>
      {#each counters as [key, label, operations] (key)}
        <tr><th scope="row">{t(label)}</th><td>{format(current?.[key], operations)}</td><td>{liveValue(key, operations)}</td></tr>
      {/each}
    </tbody>
  </table></div>
{/snippet}

<style>
  .instance-metrics { padding: 1rem; min-width: 0; container-type: inline-size; background: white; }
  .filter-row { margin: .75rem 0; align-items: end; }
  .filter-row :global(label) { flex: 1; max-width: 15rem; grid-template-columns: minmax(0,1fr); }
  .history-filters .filter-row :global(select) { width: 100%; }
  .interval input { width: 6rem; }
  .chart-title { display: flex; flex-wrap: wrap; justify-content: space-between; gap: .5rem; }
  details { border-top: 1px solid var(--line); }
  summary { padding: .75rem 0; }
  td, .numeric { text-align: end; font-variant-numeric: tabular-nums; }
  h3 { margin: 0 0 .75rem; }
</style>
