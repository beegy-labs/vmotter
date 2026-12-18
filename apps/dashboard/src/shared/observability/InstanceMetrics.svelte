<script>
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
  let historyOpen = $state(false);
  onMount(() => { historyOpen = standalone; });
  let historyRows = $state(null);
  let historyStatus = $state('');
  let cpuPercent = $state(null);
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
    if (!historyOpen) return;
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
      signal: cancellation.signal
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

  function format(value, operations) {
    if (value == null) return '—';
    return operations ? formatMetricNumber(value) : formatBytes(value);
  }
</script>

<section class="instance-metrics" class:panel={standalone} class:standalone aria-label={t('Instance metrics')}>
  {#if !standalone}<h3>{t('Instance metrics')}</h3>{/if}
  <div class="metrics-summary">
    <p>{t('CPU usage')} · {cpuPercent == null ? '—' : formatMetricNumber(cpuPercent) + '%'}</p>
    <p class="muted" role="status">
      {#if unavailable}
        {t(current ? 'Showing the last available sample.' : 'Instance metrics are temporarily unavailable.')}
      {:else if !current}
        {t('Reading instance metrics…')}
      {/if}
    </p>
  </div>
  {#if !standalone}{@render countersTable()}{/if}
  <details class="history-filters" bind:open={historyOpen}>
    <summary>{t('Usage history')}</summary>
    <HistoryPeriod {t} {windows} bind:hours={historyHours} />
    <p class="muted history-status" role="status">
      {#if historyLoading}{t('Loading history…')}{:else if historyStatus}{t(historyStatus)}{/if}
    </p>
    {#if historyRows?.length}
      {@const metric = counters.find(([key]) => key === historyMetric)}
      {@const label = t(metric?.[1] ?? 'CPU usage')}
      {@const latest = historyRows.at(-1).sampled_at_ms}
      <p>{t('Latest sample')} · <time datetime={new Date(latest).toISOString()}>{new Date(latest).toLocaleString()}</time></p>
      {#if historyEnd - latest > instancePlotGap}
        <p class="muted" role="status">{t('Recent samples are missing.')}</p>
      {/if}
      <label>
        {t('History metric')}
        <select bind:value={historyMetric}>
          <option value="cpu">{t('CPU usage')}</option>
          {#each counters as [key, label]}<option value={key}>{t(label)}</option>{/each}
        </select>
      </label>
      {#key historyMetric}
        <HistoryChart points={instanceHistoryPoints(historyRows, historyMetric)} hours={loadedHistoryHours}
          end={historyEnd} {label} {t} maximumGap={instancePlotGap}
          format={(value) => historyMetric === 'cpu' ? formatMetricNumber(value) + '%' : format(value, metric?.[2]) + '/s'} />
      {/key}
      <p>{t('Recorded samples')} · {historyRows.length} <small>({t('Latest 12 shown')})</small></p>
      <div class="table-scroll"><table>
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
      </table></div>
    {:else if historyRows && !historyLoading && !historyStatus}
      <p role="status">{t('No samples in this period.')}</p>
    {/if}
  </details>
  {#if standalone}{@render countersTable()}{/if}
</section>

{#snippet countersTable()}
  <div class="table-scroll"><table>
    <thead><tr><th>{t('Metric')}</th><th>{t('Total')}</th><th>{t('Per second')}</th></tr></thead>
    <tbody>
      {#each counters as [key, label, operations] (key)}
        <tr><th scope="row">{t(label)}</th><td>{format(current?.[key], operations)}</td><td>{format(rates[key], operations)}</td></tr>
      {/each}
    </tbody>
  </table></div>
{/snippet}

<style>
  .instance-metrics { padding: 1rem 1.2rem; border-top: 1px solid var(--line); }
  .standalone { display: flex; flex-direction: column; }
  .standalone details { margin: 0 0 1rem; }
  .metrics-summary { margin-bottom: .55rem; font-variant-numeric: tabular-nums; }
  .metrics-summary .muted, .history-status { min-height: 1.55em; }
  td { width: 26%; font-variant-numeric: tabular-nums; }
  details { margin-top: 1rem; }
  summary { cursor: pointer; font-weight: 600; }
  h3 { margin: 0 0 .5rem; }
</style>
