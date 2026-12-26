<script>
  import { untrack } from 'svelte';
  import { createInstallationReader } from '../../shared/observability/monitor-client.js';
  import { observationOptions, observationRefreshMs } from '../../shared/observability/observation.js';
  import HistoryChart from '../../shared/charts/HistoryChart.svelte';
  import HistoryPeriod from '../../shared/charts/HistoryPeriod.svelte';
  import MetricPicker from '../../shared/charts/MetricPicker.svelte';
  import { formatByteRate, formatMetricNumber } from '../../shared/format/format-metrics.js';
  import { combinedPoints, storedSeries } from './stored-series.js';

  let { api, t, kind, host = '', clusters = [], servers = [], hours: hoursProp = 1, embedded = false, heading = true, measurements = null } = $props();
  const read = untrack(() => createInstallationReader(api, ['metrics:read']));
  const periods = [1, 6, 24];
  const titles = { physical: 'Physical host history', vks: 'VKS node history', edge: 'Edge traffic' };
  const labels = { cpu: 'CPU usage', memory: 'Memory', rx: 'Network RX', tx: 'Network TX' };
  let hours = $state(untrack(() => hoursProp));
  const targets = $derived(clusters.map(item => typeof item === 'string' ? { id: item, label: item } : item));
  let selectedCluster = $state('');
  const cluster = $derived(targets.length === 1 ? targets[0].id :
    targets.find(item => item.id === selectedCluster)?.id ?? '');
  let selected = $state('');
  let role = $state('');
  let metric = $state('');
  let history = $state(null);
  let error = $state('');
  let reload;
  const metrics = $derived(measurements ?? (kind === 'edge' ? ['rx', 'tx'] : ['cpu', 'memory', 'rx', 'tx']));
  const series = $derived(history ? storedSeries(history.rows, kind, history.step_ms) : []);
  const eligible = $derived(series.filter(source => !role || source.role === role));
  const visible = $derived(selected && eligible.some(source => source.id === selected)
    ? eligible.filter(source => source.id === selected) : eligible);
  const pointsByMetric = $derived(Object.fromEntries(metrics.map(key => [key, combinedPoints(visible, key)])));
  const activeMetric = $derived(metric || (kind === 'edge' ? 'rx' : kind === 'physical'
    && !pointsByMetric.cpu.length && pointsByMetric.memory.length ? 'memory' : 'cpu'));
  const points = $derived(pointsByMetric[activeMetric]);
  const latest = $derived(points.at(-1));
  const hostNames = $derived(new Map(servers.filter(server => server.worker_id).map(server => [server.worker_id, server.name])));

  function format(value, key = activeMetric) {
    return key === 'rx' || key === 'tx' ? formatByteRate(value)
      : value == null ? '—' : formatMetricNumber(value) + '%';
  }

  export function refresh() {
    void reload?.();
  }

  $effect(() => {
    const params = new URLSearchParams({ kind, hours: embedded ? hoursProp : hours });
    if (host) params.set('host', host);
    if (cluster && kind === 'vks') params.set('cluster', cluster);
    const controller = new AbortController();
    let timer;
    let pending = false;
    async function load() {
      if (pending) return;
      pending = true;
      clearTimeout(timer);
      try {
        const response = await read('installation/history?' + params, observationOptions(controller.signal));
        if (!controller.signal.aborted) {
          history = response;
          error = '';
        }
      } catch (failure) {
        if (!controller.signal.aborted) {
          if ([401, 403].includes(failure.status)) history = null;
          error = failure.status === 404 ? 'History collection is not configured.' : failure.message;
        }
      } finally {
        pending = false;
        if (!controller.signal.aborted) timer = setTimeout(load, observationRefreshMs);
      }
    }
    history = null;
    error = '';
    reload = load;
    void load();
    return () => { reload = undefined; controller.abort(); clearTimeout(timer); };
  });
</script>

<section class="panel stored-history">
  {#if heading}<div class="panel-heading"><h2>{t(titles[kind])}</h2></div>{/if}
  <div class="history-body">
    <div class="filter-row">
      {#if !embedded}<HistoryPeriod {t} windows={periods} bind:hours />{/if}
      {#if kind === 'vks'}
        {#if clusters.length > 1}
          <label>{t('Cluster')}
            <select value={cluster} onchange={event => { selectedCluster = event.currentTarget.value; selected = ''; }}>
              <option value="">{t('All clusters')}</option>
              {#each targets as item (item.id)}<option value={item.id}>{item.label}</option>{/each}
            </select>
          </label>
        {/if}
        <label>{t('Role')}
          <select aria-label={t('Role')} bind:value={role} onchange={() => selected = ''}>
            <option value="">{t('All nodes')}</option>
            <option value="master">{t('VKS masters')}</option>
            <option value="worker">{t('VKS workers')}</option>
          </select>
        </label>
      {/if}
      {#if !host && eligible.length > 1}
        <label>{t(kind === 'physical' ? 'Physical server' : 'Node')}
          <select bind:value={selected}>
            <option value="">{t('All observed sources')}</option>
            {#each eligible as source (source.id)}
              <option value={source.id}>{hostNames.get(source.id) ?? (source.name === source.id ? source.id.slice(0, 8) : source.name)}{#if !cluster && source.cluster} · {targets.find(target => target.id === source.cluster)?.label ?? source.cluster}{/if}</option>
            {/each}
          </select>
        </label>
      {/if}
    </div>
    {#if error}
      <p role="status">{t(error)}</p>
      {#if history}<p class="muted">{t('Showing the last available sample.')}</p>{/if}
    {/if}
    {#if history}
      <MetricPicker label={t('History metric')} bind:selected={() => activeMetric, key => metric = key}
        items={metrics.map(key => ({key, label: t(labels[key]), value: format(pointsByMetric[key].at(-1)?.value, key)}))} />
      {#if latest}
        <small>{t('Latest sample')} · <time datetime={new Date(latest.sampled).toISOString()}>{new Date(latest.sampled).toLocaleString()}</time>
          · {t('Observed sources')} {latest.count} / {visible.length}</small>
        {#key activeMetric}
          <HistoryChart {points} hours={(history.to_ms - history.from_ms) / 3_600_000}
            end={history.to_ms} label={t(labels[activeMetric])} {t}
            format={value => format(value)} maximumGap={history.step_ms * 1.5} />
        {/key}
      {:else}<p class="muted" role="status">{t(visible.length ? 'No samples for this metric in this period.' : 'No samples in this period.')}</p>{/if}
    {:else if !error}<p class="muted" role="status">{t('Loading history…')}</p>{/if}
  </div>
</section>

<style>
  .history-body { display: grid; gap: .85rem; padding: 1rem; }
  .filter-row { align-items: end; flex-wrap: wrap; }
  .filter-row label { flex: 1 1 11rem; max-width: 17rem; }
  p { margin: 0; }
</style>
