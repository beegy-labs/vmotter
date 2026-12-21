<script>
  import { createMonitorClient } from '../../shared/observability/monitor-client.js';
  import SampleDetails from '../../shared/charts/SampleDetails.svelte';
  import HistoryPeriod from '../../shared/charts/HistoryPeriod.svelte';
  import { onMount, untrack } from 'svelte';
  import { formatBytes, formatMetricNumber } from '../../shared/format/format-metrics.js';
  import HistoryChart from '../../shared/charts/HistoryChart.svelte';
  import { trafficWindow, periodResponseRate, legacyHistoryWindows, trafficHistoryPoints, trafficPlotGap } from '../../shared/charts/history-series.js';
  let { api, id, t, windows = legacyHistoryWindows, endpoint = null, expanded = false, monitorCapabilities = false, updateTraffic } = $props();
  let open = $state(false);
  onMount(() => { open = expanded; return () => lifetime.abort(); });
  const lifetime = new AbortController();
  let mode = $state(untrack(() => monitorCapabilities ? null : 'legacy'));
  let generation = $state(0);
  const client = untrack(() => createMonitorClient(api, id, monitorCapabilities, (changed) => {
    rows = null;
    mode = null;
    updateTraffic?.(null, null);
    if (changed) generation++;
  }, lifetime.signal, fetch, 'load_balancer'));
  let hours = $state(untrack(() => windows[0]));
  let rows = $state(null);
  let end = $state(0);
  let hostname = $state('');
  let metric = $state('requests');
  let incompleteEdges = $state(false);
  let hostnames = $derived([...new Set(rows?.map((row) => row.hostname) ?? [])].sort());
  let selectedHost = $derived(mode === 'monitor' ? hostnames[0] : endpoint ?? (hostnames.includes(hostname) ? hostname : hostnames[0]));
  let samples = $derived(rows?.filter(row => row.hostname === selectedHost) ?? []);
  let rate = $derived(periodResponseRate(samples));
  let retry = $state(0);
  const labels = {
    requests: 'Requests per minute', error_rate: '5xx rate', received_bytes: 'RX per minute', sent_bytes: 'TX per minute'
  };

  function format(value) {
    if (metric === 'received_bytes' || metric === 'sent_bytes') return formatBytes(value);
    return formatMetricNumber(value) + (metric === 'error_rate' ? '%' : '');
  }
  let error = $state('');

  $effect(() => {
    if ((!open && !expanded) || !hours) return;
    void retry;
    void generation;
    const period = hours;
    const request = new AbortController();
    let timer;
    error = '';
    async function load() {
      try {
        const result = await client.read('traffic', period, {
          signal: AbortSignal.any([request.signal, AbortSignal.timeout(15000)]),
          cache: 'no-store',
        });
        if (request.signal.aborted) return;
        model(result);
      } catch (failure) {
        if (!request.signal.aborted) {
          error = failure.status === 404 ? 'Load balancer history is not available.'
            : 'Load balancer history is temporarily unavailable.';
        }
      } finally {
        if (!request.signal.aborted) timer = setTimeout(load, 5000);
      }
    }
    function model(result) {
      mode = result.mode;
      end = Date.now();
      error = '';
      if (mode === 'disabled') {
        rows = [];
        error = 'Load balancer history is not available.';
        updateTraffic?.(mode, null);
      } else if (mode === 'monitor') {
        rows = result.data.windows.map(row => ({
          window_start: Number(row.window_start),
          requests: Number(row.requests),
          errors_5xx: Number(row.errors_5xx),
          received_bytes: Number(row.received_bytes),
          sent_bytes: Number(row.sent_bytes),
          hostname: t('All endpoints'),
        }));
        incompleteEdges = result.data.expected_edges != null && result.data.windows.some(row =>
          row.observed_edges != null && Number(row.observed_edges) < result.data.expected_edges);
        updateTraffic?.(mode, rows.at(-1) ?? null);
      } else {
        rows = result.data;
        updateTraffic?.(mode, null);
      }
    }
    untrack(() => { void load(); });
    return () => {
      request.abort();
      clearTimeout(timer);
    };
  });
</script>

<details class="history-filters" bind:open>
  <summary>{t('Traffic history')}</summary>
  <HistoryPeriod {t} {windows} bind:hours={hours} />
  {#if !hours}
    <p role="status">{t('Load balancer history is not available.')}</p>
  {:else if error}
    <p role="status">{t(error)}</p>
    <button class="secondary" onclick={() => retry++}>{t('Retry')}</button>
  {:else if rows?.length}
    {#if mode === 'monitor' && incompleteEdges}<p role="status">{t('Some Edge observations are missing.')}</p>{/if}
    {#if !endpoint && mode !== 'monitor'}
      <label>
        {t('Hostname')}
        <select value={selectedHost} onchange={(event) => { hostname = event.currentTarget.value; }}>
          {#each hostnames as host}<option value={host}>{host}</option>{/each}
        </select>
      </label>
    {/if}
    {#if samples.length}
      {@const period = trafficWindow(samples, end)}
      {#if period}
        <small>{t('Latest sample')} · {new Date(period.latest).toLocaleString()}</small>
        {#if period.missing}<p role="status">{t('Recent samples are missing.')}</p>{/if}
      {/if}
      <p>{t('Observed minutes')} · {t('5xx rate')} · {rate == null ? '—' : formatMetricNumber(rate) + '%'}
        {#if samples.every(row => row.requests === 0)}({t('No requests')}){/if}
      </p>
      <label>
        {t('History metric')}
        <select bind:value={metric}>
          {#each Object.entries(labels) as [key, label]}<option value={key}>{t(label)}</option>{/each}
        </select>
      </label>
      {#key [selectedHost, metric].join(':')}
        <HistoryChart points={trafficHistoryPoints(rows, selectedHost, metric)} {hours} {end}
          label={t(labels[metric])} {t} {format} maximumGap={trafficPlotGap} />
      {/key}
      <SampleDetails {t} count={samples.length}>
        <table>
        <thead><tr><th scope="col">{t('Sample time')}</th><th scope="col">{t('Hostname')}</th><th scope="col">{t('Requests')}</th><th scope="col">5xx</th><th scope="col">RX</th><th scope="col">TX</th></tr></thead>
        <tbody>
          {#each [...samples].sort((a, b) => b.window_start - a.window_start).slice(0, 12) as row (`${row.window_start}:${row.hostname}`)}
            <tr><td>{new Date(row.window_start * 1000).toLocaleString()}</td><td>{row.hostname}</td><td>{row.requests}</td><td>{row.errors_5xx}</td><td>{formatBytes(row.received_bytes)}</td><td>{formatBytes(row.sent_bytes)}</td></tr>
          {/each}
        </tbody>
      </table>
      </SampleDetails>
    {:else}
      <p role="status">{t('No observed traffic in this period.')}</p>
    {/if}
  {:else if rows}
    <p role="status">{t('No observed traffic in this period.')}</p>
  {:else}
    <p role="status">{t('Loading history…')}</p>
  {/if}
</details>

<style>
  details { margin: 1rem; }
  summary { cursor: pointer; font-weight: 600; }
</style>
