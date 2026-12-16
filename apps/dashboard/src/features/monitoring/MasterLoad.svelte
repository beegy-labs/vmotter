<script>
  import { observationLabels, observationOptions } from "../../shared/observability/observation.js";
  import { masterSample } from './master-load.js';
  import { formatBytes, formatMetricNumber, formatByteRate as speed } from '../../shared/format/format-metrics.js';
  import HistoryChart from '../../shared/charts/HistoryChart.svelte';

  let { api, t, updated, clusters } = $props();
  let selected = $state('');
  let cluster = $derived(clusters.includes(selected) ? selected : clusters[0]);
  let report = $state(null);
  let collections = $state({});
  let failure = $state('');
  const metrics = ['cpu', 'memory', 'rxRate', 'txRate'];
  let metric = $state('cpu');
  const percent = value => value == null ? '—' : formatMetricNumber(value) + '%';
  const format = key => key.endsWith('Rate') ? speed : percent;
  const label = key => ({cpu:'CPU', memory:t('Memory'), rxRate:'RX', txRate:'TX'})[key];

  async function collect(id, signal) {
    try {
      const next = await api('/api/kubernetes/overview?cluster=' + encodeURIComponent(id), observationOptions(signal));
      if (signal.aborted) return;
      if (next.collection_state !== 'current') {
        failure = observationLabels[next.collection_state] ?? 'Collection failed';
        return;
      }
      const series = {};
      const now = Date.now();
      for (const node of next.nodes.filter(n => n.master)) {
        const history = (collections[node.uid] ?? []).filter(p => p.time >= now - 600000);
        const last = history.at(-1);
        const point = masterSample(node, last, now);
        if (point && (!last || point.time > last.time)) history.push(point);
        series[node.uid] = history;
      }
      collections = series;
      report = next.nodes.filter(n => n.master);
      failure = '';
    } catch {
      if (!signal.aborted) failure = 'Collection failed';
    }
  }
  $effect(() => {
    const id = cluster;
    collections = {};
    report = null;
    failure = '';
    if (!id) failure = 'Waiting for observation';
  });
  $effect(() => {
    const controller = new AbortController();
    if (updated && cluster) void collect(cluster, controller.signal);
    return () => controller.abort();
  });
</script>

<section class="panel">
  <div class="panel-heading">
    <h2>{t('VKS master load')}</h2>
    {#if clusters.length > 1}
      <select aria-label={t('Cluster')} value={cluster} onchange={event => selected = event.currentTarget.value}>
        {#each clusters as id}<option value={id}>{id}</option>{/each}
      </select>
    {:else}<small>{cluster ?? ''}</small>{/if}
  </div>
  {#if failure || !report}
    <p role="status">{t(failure || 'Loading…')}</p>
  {:else}
    {#each report as node (node.uid)}
      {@const history = collections[node.uid]}
      {@const last = history.at(-1)}
      {@const sample = last && last.time === Date.parse(node.sampled) && updated.getTime() - last.time <= 90000 ? last : null}
      {@const points = history.filter(p => p[metric] != null).map(p => ({time:p.time,value:p[metric]}))}
      <article>
        <div class="identity"><strong>{node.name}</strong>
          <span class:error={!node.ready}>{t(node.ready ? 'Ready' : 'Unavailable')}</span>
          <small>{sample ? new Date(sample.time).toLocaleString() : t('Waiting for observation')}</small>
        </div>
        <div class="metrics">
          {#each metrics as key}
            <button class="secondary" aria-pressed={metric === key} onclick={() => metric = key}>
              <span>{label(key)}</span>
              <strong>{format(key)(sample?.[key])}</strong>
              <small>
                {#if key === 'cpu'}
                  {sample?.cpu != null ? (node.usedCpu / 1e9).toFixed(2) : '—'} / {node.cpu} CPU
                {:else if key === 'memory'}
                  {sample?.memory != null ? formatBytes(node.usedMemory) : '—'} / {formatBytes(node.memory)}
                {:else}
                  {t('Total')} · {formatBytes(sample?.[key === 'rxRate' ? 'rx' : 'tx'])}
                {/if}
              </small>
            </button>
          {/each}
        </div>
        {#if points.length > 1}
          {#key metric}
            <HistoryChart {points} hours={1/6} end={Math.max(updated.getTime(),points.at(-1).time)}
              label={label(metric)} format={format(metric)} maximumGap={90000} {t} />
          {/key}
        {/if}
        <small>{t('Live samples from this view, up to 10 minutes. Rates require two samples.')}</small>
      </article>
    {:else}<p>{t('No VKS masters reported.')}</p>{/each}
  {/if}
</section>

<style>
  article,p { padding:1rem; margin:0; overflow-wrap:anywhere }
  article + article { border-top:1px solid var(--line) }
  .identity { display:flex; gap:.5rem 1rem; flex-wrap:wrap; align-items:baseline }
  .identity small { margin-left:auto }
  .metrics { display:grid; grid-template-columns:repeat(auto-fit,minmax(min(12rem,100%),1fr)); gap:.6rem; margin:.8rem 0 }
  .metrics button { display:grid; text-align:left; justify-content:start; gap:.3rem; padding:.8rem; white-space:normal }
  button[aria-pressed=true] { background:#edf7f5; border-color:#176552; color:#145648 }
  strong { font-size:1.1rem; font-variant-numeric:tabular-nums }
  small { color:#526271; font-weight:400 }
  select { width:auto; max-width:50% }
</style>
