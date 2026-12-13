<script>
  import { onMount } from 'svelte';
  import { formatBytes } from './format-metrics.js';
  let { api, t } = $props();
  let data = $state(null);
  let previous = new Map();
  let busy = $state(false);
  let error = $state('');
  let filter = $state('');
  let scope = $state('all');
  let timestamp = $state('');
  let nodes = $derived(data?.nodes ?? []);
  let pods = $derived(data?.pods ?? []);
  let visible = $derived(pods.filter(pod => (!filter || pod.node === filter) && (scope === 'all' || !pod.ready)));
  const sum = (rows, key) => rows.length && rows.every(row => Number.isFinite(row[key]))
    ? rows.reduce((total, row) => total + row[key], 0) : null;
  const cpu = value => value == null ? '—' : (value / 1e9).toFixed(2);
  const rate = value => value == null ? '—' : formatBytes(value) + '/s';

  async function refresh() {
    if (busy) return;
    busy = true;
    try {
      const report = await api('/api/kubernetes/overview', { cache: 'no-store' });
      for (const node of report.nodes) {
        const last = previous.get(node.name);
        const seconds = (Date.parse(node.sampled) - Date.parse(last?.sampled)) / 1000;
        for (const key of ['rx', 'tx']) {
          if (seconds > 0 && node[key] != null && last[key] != null && node[key] >= last[key]) {
            node[key + 'Rate'] = (node[key] - last[key]) / seconds;
          }
        }
      }
      previous = new Map(report.nodes.map(node => [node.name, node]));
      data = report;
      timestamp = new Date().toLocaleTimeString();
      error = '';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
  onMount(() => {
    void refresh();
    const timer = setInterval(refresh, 30000);
    return () => clearInterval(timer);
  });
</script>

<header class="page-title">
  <div><h1>Kubernetes</h1><p class="muted">{timestamp} · {t('Refresh every 30 seconds')}</p></div>
  <button class="secondary" disabled={busy} onclick={refresh}>{t('Refresh')}</button>
</header>
{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if data}
  <dl class="instance-stats">
    <div><dt>{t('Ready nodes')}</dt><dd>{nodes.filter(node => node.ready).length} / {nodes.length}</dd></div>
    <div><dt>{t('Ready pods')}</dt><dd>{pods.filter(pod => pod.ready).length} / {pods.length}</dd></div>
    <div><dt>{t('Pending pods')}</dt><dd>{pods.filter(pod => pod.phase === 'Pending').length}</dd></div>
  </dl>
  <section class="panel">
    <div class="panel-heading"><h2>{t('Node usage')}</h2></div>
    <div class="table-scroll">
      <table>
        <thead><tr><th>{t('Nodes')}</th><th>Pods</th><th>CPU</th><th>{t('Memory')}</th><th>RX</th><th>TX</th></tr></thead>
        <tbody>
          {#each nodes as node (node.name)}
            <tr>
              <td><button class="text-button" onclick={() => { filter = node.name; scope = 'all'; }}>{node.name}</button>
                <small>{t(node.master ? 'Control plane' : 'Kubernetes worker')} · {t(node.ready ? 'Ready' : 'Unavailable')}</small></td>
              <td>{pods.filter(pod => pod.node === node.name).length} / {node.slots}</td>
              <td>{cpu(node.usedCpu)} / {node.cpu}</td>
              <td>{formatBytes(node.usedMemory)} / {formatBytes(node.memory)}</td>
              <td>{rate(node.rxRate)}<small>{formatBytes(node.rx)}</small></td>
              <td>{rate(node.txRate)}<small>{formatBytes(node.tx)}</small></td>
            </tr>
          {/each}
        </tbody>
        <tfoot><tr><th>{t('Total')}</th><td>{pods.length} / {sum(nodes,'slots')}</td><td>{cpu(sum(nodes,'usedCpu'))} / {sum(nodes,'cpu')}</td>
          <td>{formatBytes(sum(nodes,'usedMemory'))} / {formatBytes(sum(nodes,'memory'))}</td>
          <td>{rate(sum(nodes,'rxRate'))}</td><td>{rate(sum(nodes,'txRate'))}</td></tr></tfoot>
      </table>
    </div>
    <p class="empty muted">{t('Node interfaces · rates after two samples · cumulative bytes below')}</p>
  </section>
  <section class="panel">
    <div class="list-toolbar">
      <h2>Pods ({visible.length})</h2>
      <select aria-label={t('Nodes')} bind:value={filter}>
        <option value="">{t('All nodes')}</option>
        {#each nodes as node}<option value={node.name}>{node.name}</option>{/each}
      </select>
      <select aria-label={t('Status')} bind:value={scope}>
        <option value="all">{t('All statuses')}</option><option value="issues">{t('Not ready')}</option>
      </select>
    </div>
    <div class="table-scroll"><table>
      <thead><tr><th>Pod</th><th>Namespace</th><th>{t('Nodes')}</th><th>{t('Status')}</th></tr></thead>
      <tbody>
        {#each visible as pod}
          <tr><td>{pod.name}</td><td>{pod.namespace}</td><td>{pod.node ?? '—'}</td>
            <td><span class="pill" class:green={pod.ready}>{pod.ready ? t('Ready') : pod.phase === 'Running' ? t('Not ready') : pod.phase}</span></td></tr>
        {/each}
      </tbody>
    </table></div>
  </section>
{:else if !error}<p role="status">{t('Loading workers…')}</p>{/if}

<style>
  .text-button { font-size: .85rem; overflow-wrap: anywhere; }
  td { min-width: 6rem; }
  td:first-child { min-width: 12rem; }
  tfoot { font-weight: 700; background: var(--canvas); }
</style>
