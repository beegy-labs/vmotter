<script>
  import SampleDetails from '../../shared/charts/SampleDetails.svelte';
  import HistoryPeriod from '../../shared/charts/HistoryPeriod.svelte';
  import { onMount, untrack } from 'svelte';
  import { formatBytes, formatMetricNumber } from '../../shared/format/format-metrics.js';
  import HistoryChart from '../../shared/charts/HistoryChart.svelte';
  import { trafficWindow, periodResponseRate, legacyHistoryWindows, trafficHistoryPoints, trafficPlotGap } from '../../shared/charts/history-series.js';
  let { api, id, t, windows = legacyHistoryWindows, endpoint = null, expanded = false } = $props();
  let open = $state(false);
  onMount(() => { open = expanded; });
  let hours = $state(untrack(() => windows[0]));
  let rows = $state(null);
  let end = $state(0);
  let hostname = $state('');
  let metric = $state('requests');
  let hostnames = $derived([...new Set(rows?.map((row) => row.hostname) ?? [])].sort());
  let selectedHost = $derived(endpoint ?? (hostnames.includes(hostname) ? hostname : hostnames[0]));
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
    if (!open || !hours) return;
    void retry;
    const resource = id;
    const period = hours;
    const request = new AbortController();
    rows = null;
    error = '';
    api(`/api/load-balancers/${resource}/history?hours=${period}`, {
      signal: AbortSignal.any([request.signal, AbortSignal.timeout(15000)]),
      cache: 'no-store'
    }).then((result) => {
      if (!request.signal.aborted) {
        end = Date.now();
        rows = result;
      }
    }).catch((failure) => {
      if (!request.signal.aborted) error = failure.status === 404
        ? 'Load balancer history is not available.' : 'Load balancer history is temporarily unavailable.';
    });
    return () => request.abort();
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
    {#if !endpoint}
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
