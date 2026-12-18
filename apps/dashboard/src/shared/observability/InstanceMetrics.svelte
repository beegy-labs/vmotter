<script>
  import MetricPicker from '../charts/MetricPicker.svelte';
  import SampleDetails from '../charts/SampleDetails.svelte';
  import HistoryPeriod from '../charts/HistoryPeriod.svelte';
  import { onMount, untrack } from 'svelte';
  import { formatBytes, formatMetricNumber } from '../format/format-metrics.js';
  import HistoryChart from '../charts/HistoryChart.svelte';
  import { legacyHistoryWindows, counterRate, cpuUtilization, instanceHistoryPoints, instancePlotGap } from '../charts/history-series.js';
  let { id, api, t, windows = legacyHistoryWindows, standalone = false } = $props();
  let current = $state(null);
  let rates = $state({});
  let historyHours = $state(untrack(() => windows[0]));
  let historyMetric = $state('cpu');
  let historyEnd = $state(0);
  let loadedHistoryHours = $state(untrack(() => windows[0]));
  let historyLoading = $state(false);
  let retry = $state(0);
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

  onMount(() => {
    const instance = id;
    const cancellation = new AbortController();
    let timer;
    let previous;
    async function refresh() {
      try {
        const values = await api(`/api/instances/${instance}/metrics`, {
          signal: AbortSignal.any([cancellation.signal, AbortSignal.timeout(15000)]),
          cache: 'no-store',
        });
        if (cancellation.signal.aborted) return;
        unavailable = values.cpu_time_ns == null && counters.every(([key]) => values[key] == null);
        if (!unavailable) {
          const time = performance.now();
          const elapsed = values.sampled_at_ms != null && previous?.values.sampled_at_ms != null
            ? values.sampled_at_ms - previous.values.sampled_at_ms
            : time - previous?.time;
          if (previous == null || elapsed > 0) {
            waiting = !previous || elapsed > instancePlotGap;
            cpuPercent = cpuUtilization(values, previous?.values, elapsed, instancePlotGap);
            rates = Object.fromEntries(counters.map(([key]) => [
              key, counterRate(values[key], previous?.values[key], elapsed, instancePlotGap)
            ]));
            current = values;
            previous = { values, time };
          }
        }
      } catch {
        if (cancellation.signal.aborted) return;
        unavailable = true;
      }
      timer = setTimeout(refresh, 5000);
    }
    void refresh();
    return () => {
      cancellation.abort();
      clearTimeout(timer);
    };
  });

  $effect(() => {
    const instance = id;
    const hours = historyHours;
    void retry;
    if (!hours) {
      historyStatus = 'Instance history is not enabled.';
      return;
    }
    const cancellation = new AbortController();
    historyRows = null;
    historyLoading = true;
    historyStatus = '';
    api(`/api/instances/${instance}/history?hours=${hours}`, {
      cache: 'no-store',
      signal: AbortSignal.any([cancellation.signal, AbortSignal.timeout(15000)])
    }).then((rows) => {
      if (!cancellation.signal.aborted) {
        historyEnd = Date.now();
        loadedHistoryHours = hours;
        historyRows = rows;
      }
    }).catch((error) => {
      if (!cancellation.signal.aborted) historyStatus = error.message;
    }).finally(() => {
      if (!cancellation.signal.aborted) historyLoading = false;
    });
    return () => cancellation.abort();
  });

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
  {#if !standalone}<h3>{t('Instance metrics')}</h3>{/if}
  {#if unavailable || !current}
    <p class="muted" role="status">
      {t(unavailable ? (current ? 'Showing the last available sample.' : 'Instance metrics are temporarily unavailable.') : 'Reading instance metrics…')}
    </p>
  {/if}
  {#if current?.sampled_at_ms}
    <small>{t('Latest sample')} · {new Date(current.sampled_at_ms).toLocaleString()}</small>
  {/if}
  {#if current && !unavailable && waiting}
    <small role="status">{t('Waiting for the next sample.')}</small>
  {/if}
  <MetricPicker label={t('History metric')} bind:selected={historyMetric} disabled={!historyHours}
    items={[['cpu', 'CPU usage'], ...counters].map(([key, name, operations]) => ({
      key, label: t(name), value: liveValue(key, operations)
    }))} />
  <div class="history-filters">
    {#if historyHours}
      <div class="filter-row">
        <HistoryPeriod {t} {windows} bind:hours={historyHours} />
        <button type="button" class="secondary" disabled={historyLoading} onclick={() => retry++}>{t('Refresh')}</button>
      </div>
    {/if}
    {#if historyLoading}
      <p role="status">{t('Loading history…')}</p>
    {:else if historyStatus}
      <p role="status">{t(historyStatus)}</p>
    {:else if historyRows?.length}
      {@const metric = counters.find(([key]) => key === historyMetric)}
      {@const label = t(metric?.[1] ?? 'CPU usage')}
      {@const latest = historyRows.at(-1).sampled_at_ms}
      <div class="chart-title">
        <strong>{label} · {historyMetric === 'cpu' ? '%' : t('Per second')}</strong>
        <small>{t('Usage history')} · {t('Latest sample')} · <time datetime={new Date(latest).toISOString()}>{new Date(latest).toLocaleString()}</time></small>
      </div>
      {#if historyEnd - latest > instancePlotGap}
        <p class="muted" role="status">{t('Recent samples are missing.')}</p>
      {/if}
      {#key historyMetric}
        <HistoryChart points={instanceHistoryPoints(historyRows, historyMetric)} hours={loadedHistoryHours}
          end={historyEnd} {label} {t} maximumGap={instancePlotGap}
          format={(value) => historyMetric === 'cpu' ? formatMetricNumber(value) + '%' : format(value, metric?.[2]) + '/s'} />
      {/key}
      <SampleDetails {t} count={historyRows.length}>
        <table>
        <thead><tr>
          <th scope="col">{t('Sample time')}</th>
          {#each counters as [, label]}<th scope="col">{t(label)}</th>{/each}
        </tr></thead>
        <tbody>
          {#each historyRows.slice(-12).reverse() as sample (sample.sampled_at_ms)}
            <tr>
              <th scope="row">{new Date(sample.sampled_at_ms).toLocaleString()}</th>
              {#each counters as [key, , operations]}<td>{format(sample[key], operations)}</td>{/each}
            </tr>
          {/each}
        </tbody>
      </table>
      </SampleDetails>
    {:else if historyRows && !historyLoading && !historyStatus}
      <p role="status">{t('No samples in this period.')}</p>
    {/if}
  </div>
  <details>
    <summary>{t('Total')} · {t('Per second')}</summary>
    {@render countersTable()}
  </details>
</section>

{#snippet countersTable()}
  <div class="table-scroll"><table>
    <thead><tr><th>{t('Metric')}</th><th class="numeric">{t('Total')}</th><th class="numeric">{t('Per second')}</th></tr></thead>
    <tbody>
      {#each counters as [key, label, operations] (key)}
        <tr><th scope="row">{t(label)}</th><td>{format(current?.[key], operations)}</td><td>{format(rates[key], operations)}</td></tr>
      {/each}
    </tbody>
  </table></div>
{/snippet}

<style>
  .instance-metrics { padding: 1rem; min-width: 0; container-type: inline-size; background: white; }
  .filter-row { margin: .75rem 0; align-items: end; }
  .filter-row :global(label) { flex: 1; max-width: 15rem; grid-template-columns: minmax(0,1fr); }
  .history-filters .filter-row :global(select) { width: 100%; }
  .instance-metrics .filter-row button { min-height: 2.55rem; padding: .45rem .7rem; }
  .chart-title { display: flex; flex-wrap: wrap; justify-content: space-between; gap: .5rem; }
  details { border-top: 1px solid var(--line); }
  summary { padding: .75rem 0; }
  td, .numeric { text-align: end; font-variant-numeric: tabular-nums; }
  h3 { margin: 0 0 .75rem; }
</style>
