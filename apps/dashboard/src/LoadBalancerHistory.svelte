<script>
  import { formatBytes } from './format-bytes.js';
  import HistoryChart from './HistoryChart.svelte';
  import { trafficHistoryPoints, trafficPlotGap } from './history-series.js';
  let { api, id, t } = $props();
  let open = $state(false);
  let hours = $state(1);
  let rows = $state(null);
  let end = $state(0);
  let hostname = $state('');
  let metric = $state('requests');
  let hostnames = $derived([...new Set(rows?.map((row) => row.hostname) ?? [])].sort());
  let selectedHost = $derived(hostnames.includes(hostname) ? hostname : hostnames[0]);
  const labels = {
    requests: 'Requests per minute', error_rate: '5xx rate', received_bytes: 'RX per minute', sent_bytes: 'TX per minute'
  };
  const formatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

  function format(value) {
    if (metric === 'received_bytes' || metric === 'sent_bytes') return formatBytes(value);
    return formatter.format(value) + (metric === 'error_rate' ? '%' : '');
  }
  let error = $state('');

  $effect(() => {
    if (!open) return;
    const resource = id;
    const period = hours;
    const request = new AbortController();
    rows = null;
    error = '';
    api(`/api/load-balancers/${resource}/history?hours=${period}`, {
      signal: request.signal,
      cache: 'no-store'
    }).then((result) => {
      if (!request.signal.aborted) {
        end = Date.now();
        rows = result;
      }
    }).catch((failure) => {
      if (!request.signal.aborted) error = failure.message;
    });
    return () => request.abort();
  });
</script>

<details bind:open>
  <summary>{t('Traffic history')}</summary>
  <label>
    {t('History period')}
    <select bind:value={hours}>
      <option value={1}>{t('Last hour')}</option>
      <option value={24}>{t('Last 24 hours')}</option>
    </select>
  </label>
  {#if error}
    <p role="status">{t(error)}</p>
  {:else if rows?.length}
    <label>
      {t('Hostname')}
      <select value={selectedHost} onchange={(event) => { hostname = event.currentTarget.value; }}>
        {#each hostnames as host}<option value={host}>{host}</option>{/each}
      </select>
    </label>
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
    <p>{t('Recorded samples')} · {rows.length} <small>({t('Latest 12 shown')})</small></p>
    <div class="table-scroll"><table>
      <thead><tr><th scope="col">{t('Sample time')}</th><th scope="col">{t('Hostname')}</th><th scope="col">{t('Requests')}</th><th scope="col">5xx</th><th scope="col">RX</th><th scope="col">TX</th></tr></thead>
      <tbody>
        {#each rows.slice(0, 12) as row (`${row.window_start}:${row.hostname}`)}
          <tr><td>{new Date(row.window_start * 1000).toLocaleString()}</td><td>{row.hostname}</td><td>{row.requests}</td><td>{row.errors_5xx}</td><td>{formatBytes(row.received_bytes)}</td><td>{formatBytes(row.sent_bytes)}</td></tr>
        {/each}
      </tbody>
    </table></div>
  {:else if rows}
    <p role="status">{t('No observed traffic in this period.')}</p>
  {:else}
    <p role="status">{t('Loading history…')}</p>
  {/if}
</details>

<style>
  details { margin: 1rem; }
  summary { cursor: pointer; font-weight: 600; }
  label { display: flex; align-items: center; gap: .75rem; margin: .75rem 0; }
</style>
