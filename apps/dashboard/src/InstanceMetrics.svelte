<script>
  import { formatBytes } from './format-bytes.js';
  import HistoryChart from './HistoryChart.svelte';
  import { counterRate, cpuUtilization, instanceHistoryPoints, instancePlotGap } from './history-series.js';
  let { id, api, t } = $props();
  let current = $state(null);
  let rates = $state({});
  let historyHours = $state(1);
  let historyMetric = $state('cpu');
  let historyEnd = $state(0);
  let historyOpen = $state(false);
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

  $effect(() => {
    const instance = id;
    const cancellation = new AbortController();
    let timer;
    let previous;
    current = null;
    rates = {};
    unavailable = false;
    cpuPercent = null;
    async function refresh() {
      try {
        const values = await api(`/api/instances/${instance}/metrics`, {
          signal: cancellation.signal,
          cache: 'no-store',
        });
        if (cancellation.signal.aborted) return;
        const time = performance.now();
        const sourceElapsed = values.sampled_at_ms - previous?.values.sampled_at_ms;
        const elapsed = values.sampled_at_ms != null && previous?.values.sampled_at_ms != null
          ? sourceElapsed : time - previous?.time;
        cpuPercent = cpuUtilization(values, previous?.values, elapsed);
        rates = Object.fromEntries(counters.map(([key]) => [
          key, counterRate(values[key], previous?.values[key], elapsed)
        ]));
        current = values;
        unavailable = values.cpu_time_ns == null && counters.every(([key]) => values[key] == null);
        previous = { values, time };
      } catch {
        if (cancellation.signal.aborted) return;
        unavailable = true;
        previous = null;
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
    const cancellation = new AbortController();
    historyRows = null;
    historyStatus = '';
    api(`/api/instances/${instance}/history?hours=${hours}`, {
      cache: 'no-store',
      signal: cancellation.signal
    }).then((rows) => {
      if (!cancellation.signal.aborted) {
        historyEnd = Date.now();
        historyRows = rows;
      }
    }).catch((error) => {
      if (!cancellation.signal.aborted) historyStatus = error.message;
    });
    return () => cancellation.abort();
  });

  const operationFormatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

  function format(value, operations) {
    if (value == null) return '—';
    return operations ? operationFormatter.format(value) : formatBytes(value);
  }
</script>

<section class="instance-metrics" aria-label={t('Instance metrics')}>
  <h3>{t('Instance metrics')}</h3>
  {#if unavailable}
    <p class="muted" role="status">{t('Instance metrics are temporarily unavailable.')}</p>
  {:else if current}
    {#if current.cpu_time_ns != null}
      <p>{t('CPU usage')} · {cpuPercent == null ? '—' : operationFormatter.format(cpuPercent) + '%'}</p>
    {/if}
    <div class="table-scroll"><table>
      <thead><tr><th>{t('Metric')}</th><th>{t('Total')}</th><th>{t('Per second')}</th></tr></thead>
      <tbody>
        {#each counters as [key, label, operations] (key)}
          <tr><th scope="row">{t(label)}</th><td>{format(current[key], operations)}</td><td>{format(rates[key], operations)}</td></tr>
        {/each}
      </tbody>
    </table></div>
  {:else}
    <p class="muted" role="status">{t('Reading instance metrics…')}</p>
  {/if}
  <details bind:open={historyOpen}>
    <summary>{t('Usage history')}</summary>
    <label>
      {t('History period')}
      <select bind:value={historyHours}>
        <option value={1}>{t('Last hour')}</option>
        <option value={24}>{t('Last 24 hours')}</option>
      </select>
    </label>
    {#if historyStatus}
      <p role="status">{t(historyStatus)}</p>
    {:else if historyRows?.length}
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
        <HistoryChart points={instanceHistoryPoints(historyRows, historyMetric)} hours={historyHours}
          end={historyEnd} {label} {t} maximumGap={instancePlotGap}
          format={(value) => historyMetric === 'cpu' ? operationFormatter.format(value) + '%' : format(value, metric?.[2]) + '/s'} />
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
    {:else if historyRows}
      <p role="status">{t('No samples in this period.')}</p>
    {:else}
      <p role="status">{t('Loading history…')}</p>
    {/if}
  </details>
</section>

<style>
  .instance-metrics { margin-top: 1rem; }
  details { margin-top: 1rem; }
  summary { cursor: pointer; font-weight: 600; }
  label { display: flex; align-items: center; gap: .75rem; margin: .75rem 0; }
  h3 { margin: 0 0 .5rem; }
</style>
