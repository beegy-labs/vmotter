<script>
  import { counterRate } from '../../shared/charts/history-series.js';
  import { observationOptions, observationRefreshMs } from "../../shared/observability/observation.js";
  import { onMount } from 'svelte';
  import { formatBytes, formatByteRate as rate } from '../../shared/format/format-metrics.js';
  import { isWorker, nodeRoles } from '../../shared/observability/node-roles.js';
  let { api, t, cluster = '', region = '' } = $props();
  let data = $state(null);
  let previous = new Map();
  let busy = $state(false);
  let error = $state('');
  const lifetime = new AbortController();
  let filter = $state('');
  let scope = $state('all');
  let timestamp = $state('');
  let nodes = $derived(data?.nodes ?? []);
  let pods = $derived(data?.pods ?? []);
  let nodeQuery = $state('');
  let podQuery = $state('');
  let role = $state('all');
  let nodeLimit = $state(25);
  let podLimit = $state(25);
  let masters = $derived(nodes.filter(n => n.master));
  let workers = $derived(nodes.filter(isWorker));
  let podCounts = $derived.by(() => {
    const counts = new Map();
    for (const pod of pods) counts.set(pod.node, (counts.get(pod.node) ?? 0) + 1);
    return counts;
  });
  let shown = $derived(nodes.filter(n =>
    (role === 'all' || (role === 'issues' ? !n.ready : role === 'master' ? n.master : isWorker(n)))
    && n.name.toLowerCase().includes(nodeQuery.trim().toLowerCase())));
  let visible = $derived(pods.filter(pod => (!filter || pod.node === filter)
    && (scope === 'all' || (scope === 'pending' ? pod.phase === 'Pending' : !pod.ready))
    && (pod.namespace + '/' + pod.name).toLowerCase().includes(podQuery.trim().toLowerCase())));
  let view = $state('nodes');
  let nodeIssues = $derived(nodes.filter(n => !n.ready).length);
  let pending = $derived(pods.filter(p => p.phase === 'Pending').length);
  function showNodes(nextRole) {
    role = nextRole;
    nodeQuery = '';
    nodeLimit = 25;
    view = 'nodes';
  }
  function showPods(name) {
    filter = name;
    scope = 'all';
    podQuery = '';
    podLimit = 25;
    view = 'pods';
    if (name) document.getElementById('cluster-lists')?.scrollIntoView({block: 'start'});
  }
  const sum = (rows, key) => rows.length && rows.every(row => Number.isFinite(row[key]))
    ? rows.reduce((total, row) => total + row[key], 0) : null;
  const cpu = value => value == null ? '—' : (value / 1e9).toFixed(2);

  async function refresh() {
    if (busy) return;
    busy = true;
    try {
      const params = new URLSearchParams();
      if (cluster) params.set('cluster', cluster);
      if (region) params.set('region', region);
      const report = await api('/api/kubernetes/overview' + (params.size ? '?' + params : ''), observationOptions(lifetime.signal));
      const fresh = report.scope_revision !== data?.scope_revision || report.observed_at == null || report.observed_at !== data?.observed_at;
      if (!fresh) {
        data = { ...data, collection_state: report.collection_state };
        error = '';
        return;
      }
      for (const node of report.nodes) {
        const last = previous.get(node.name);
        const elapsed = Date.parse(node.sampled) - Date.parse(last?.sampled);
        for (const key of ['rx', 'tx']) {
          node[key + 'Rate'] = counterRate(node[key], last?.[key], elapsed);
        }
      }
      previous = new Map(report.nodes.map(node => [node.name, node]));
      data = report;
      timestamp = new Date(report.observed_at ? report.observed_at * 1000 : Date.now()).toLocaleTimeString();
      error = '';
    } catch (failure) {
      if (!lifetime.signal.aborted) error = failure.message;
    } finally {
      busy = false;
    }
  }
  onMount(() => {
    void refresh();
    const timer = setInterval(refresh, observationRefreshMs);
    return () => { clearInterval(timer); lifetime.abort(); };
  });
</script>

<header class="page-title">
  <div>
    <h1>Kubernetes{cluster ? ' · ' + cluster : ''}</h1>
    <p class="muted">{[region === 'unassigned' ? t('Unassigned region') : data?.region_name, timestamp, t('Refresh every 30 seconds')].filter(Boolean).join(' · ')}</p>
  </div>
  <button class="secondary" disabled={busy} onclick={refresh}>{t('Refresh')}</button>
</header>
{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if data?.collection_state === 'failed' || data?.collection_state === 'stale'}
  <p class="muted" role="status">{t(data.collection_state === 'failed' ? 'Kubernetes collection failed.' : 'Kubernetes data is stale.')}</p>
{/if}
{#if data}
  {#snippet health(label, ready, total, action)}
    <button class="metric" onclick={action}>
      <span>{label} ↗</span>
      <strong>{ready.toLocaleString()} <small>/ {total.toLocaleString()}</small></strong>
      <span class="track"><span style:width={total ? ready/total*100+'%' : '0%'}></span></span>
    </button>
  {/snippet}
  <div class="metrics">
    {@render health(t('VKS master')+' · '+t('Ready'), masters.filter(n => n.ready).length, masters.length, () => showNodes('master'))}
    {@render health(t('VKS worker')+' · '+t('Ready'), workers.filter(n => n.ready).length, workers.length, () => showNodes('worker'))}
    {@render health(t('Ready pods'), pods.filter(p => p.ready).length, pods.length, () => showPods(''))}
    <button class="metric" class:warning={pending > 0} onclick={() => { showPods(''); scope = 'pending'; }}>
      <span>{t('Pending pods')} ↗</span>
      <strong>{pending.toLocaleString()}</strong>
      <span class="track"><span style:width={pods.length ? pending/pods.length*100+'%' : '0%'}></span></span>
    </button>
  </div>
  <div id="cluster-lists" class="switcher">
    <button aria-pressed={view === 'nodes'} onclick={() => view = 'nodes'}>{t('VKS nodes')} · {nodes.length.toLocaleString()}</button>
    <button aria-pressed={view === 'pods'} onclick={() => view = 'pods'}>{t('Pods')} · {pods.length.toLocaleString()}</button>
    {#if nodeIssues}
      <button class="issues" onclick={() => showNodes('issues')}>{t('VKS nodes')} · {t('Not ready')} {nodeIssues} →</button>
    {/if}
  </div>
  {#if view === 'nodes'}
  <section class="panel">
    <div class="list-toolbar">
      <h2>{t('Node usage')} ({shown.length})</h2>
      <input class="instance-search" type="search" aria-label={t('Search nodes')} placeholder={t('Search nodes')} bind:value={nodeQuery} oninput={() => nodeLimit = 25} />
      <select aria-label={t('VKS nodes')} bind:value={role} onchange={() => nodeLimit = 25}>
        <option value="all">{t('All nodes')}</option>
        <option value="issues">{t('Not ready')} ({nodes.filter(n => !n.ready).length})</option>
        <option value="master">{t('VKS master')}</option>
        <option value="worker">{t('VKS worker')}</option>
      </select>

    </div>
    <div class="table-scroll">
      <table>
        <thead><tr><th>{t('VKS nodes')}</th><th>{t('Pods')}</th><th>CPU</th><th>{t('Memory')}</th><th>RX</th><th>TX</th></tr></thead>
        <tbody>
          {#each shown.slice(0, nodeLimit) as node (node.name)}
            <tr>
              <td><button class="text-button" onclick={() => showPods(node.name)}>{node.name}</button>
                <small>{nodeRoles(node, t)} · <span class:down={!node.ready}>{t(node.ready ? 'Ready' : 'Unavailable')}</span></small></td>
              <td data-label="{t('Pods')}">{podCounts.get(node.name) ?? 0} / {node.slots}</td>
              <td data-label="CPU">{cpu(node.usedCpu)} / {node.cpu}</td>
              <td data-label="{t('Memory')}">{formatBytes(node.usedMemory)} / {formatBytes(node.memory)}</td>
              <td data-label="RX">{rate(node.rxRate)}<small>{formatBytes(node.rx)}</small></td>
              <td data-label="TX">{rate(node.txRate)}<small>{formatBytes(node.tx)}</small></td>
            </tr>
          {:else}
            <tr><td colspan="6" class="empty">{t('No matching nodes')}</td></tr>
          {/each}
        </tbody>
        {#if role === 'all' && !nodeQuery}<tfoot><tr><th>{t('Total')}</th><td>{pods.length} / {sum(nodes,'slots')}</td><td>{cpu(sum(nodes,'usedCpu'))} / {sum(nodes,'cpu')}</td>
          <td>{formatBytes(sum(nodes,'usedMemory'))} / {formatBytes(sum(nodes,'memory'))}</td>
          <td>{rate(sum(nodes,'rxRate'))}</td><td>{rate(sum(nodes,'txRate'))}</td></tr></tfoot>{/if}
      </table>
    </div>
    {#if shown.length > nodeLimit}<button class="more secondary" onclick={() => nodeLimit += 25}>{t('Show more')} · {nodeLimit} / {shown.length}</button>{/if}
    <p class="empty muted">{t('Node interfaces · rates after two samples · cumulative bytes below')}</p>
  </section>
  {:else}
  <section class="panel">
    {#if filter}
      <div class="context">
        <button class="text-button" onclick={() => view = 'nodes'}>← {t('VKS nodes')}</button>
        <strong>{filter}</strong>
        <button class="quiet" onclick={() => showPods('')}>{t('All nodes')} ×</button>
      </div>
    {/if}
    <div class="list-toolbar">
      <h2>{t('Pods')} ({visible.length})</h2>
      <input type="search" class="instance-search" aria-label={t('Pod or namespace')} placeholder={t('Pod or namespace')} bind:value={podQuery} oninput={() => podLimit = 25} />
      <select aria-label={t('VKS nodes')} bind:value={filter} onchange={() => podLimit = 25}>
        <option value="">{t('All nodes')}</option>
        {#each nodes as node}<option value={node.name}>{node.name}</option>{/each}
      </select>
      <select aria-label={t('Status')} bind:value={scope} onchange={() => podLimit = 25}>
        <option value="all">{t('All statuses')}</option><option value="pending">{t('Pending pods')}</option><option value="issues">{t('Not ready')}</option>
      </select>
    </div>
    <div class="table-scroll"><table>
      <thead><tr><th>Pod</th><th>Namespace</th><th>{t('VKS nodes')}</th><th>{t('Status')}</th></tr></thead>
      <tbody>
        {#each visible.slice(0, podLimit) as pod}
          <tr><td>{pod.name}</td><td data-label="Namespace">{pod.namespace}</td><td data-label="{t('VKS nodes')}">{pod.node ?? '—'}</td>
            <td><span class="pill" class:green={pod.ready}>{pod.ready ? t('Ready') : pod.phase === 'Running' ? t('Not ready') : pod.phase}</span></td></tr>
        {:else}
          <tr><td colspan="4" class="empty">{t('No matching pods')}</td></tr>
        {/each}
      </tbody>
    </table></div>
    {#if visible.length > podLimit}<button class="more secondary" onclick={() => podLimit += 25}>{t('Show more')} · {podLimit} / {visible.length}</button>{/if}
  </section>
  {/if}
{:else if !error}<p role="status">{t('Loading workers…')}</p>{/if}

<style>
  .metrics { display:grid; grid-template-columns:repeat(4,minmax(0,1fr)); gap:.8rem; margin-bottom:1.4rem }
  .metric { display:grid; gap:.55rem; padding:1rem; border:1px solid var(--line); border-radius:var(--radius); text-align:left; color:var(--muted); white-space:normal }
  .metric:hover { border-color:var(--accent); background:#fafffb }
  .metric strong { font-size:1.75rem; line-height:1.25; color:var(--ink); font-variant-numeric:tabular-nums }
  .metric small { font-size:1rem }
  .track,.track span { display:block; height:5px; border-radius:5px; background:#e6eee8 }
  .track span { background:#21805d }
  .warning strong,.down { color:#a4411d; font-weight:700 }
  .warning .track span { background:#d78035 }
  .switcher,.context { display:flex; align-items:center; flex-wrap:wrap; gap:.5rem; margin-bottom:.8rem }
  .context { background:#edf7ef; padding:.5rem 1rem; margin:0; overflow-wrap:anywhere }
  .switcher button { background:transparent; border-color:transparent }
  .switcher [aria-pressed=true] { color:white; background:var(--accent) }
  .switcher .issues { margin-left:auto; color:#8a351c; background:#ffede3 }
  .switcher button:hover { border-color:currentColor }
  .list-toolbar h2 { margin-right:auto }
  tbody tr:hover { background:#f5faf6 }
  .list-toolbar select { max-width:min(100%,18rem) }
  @media(max-width:520px) {
    .metrics { gap:.4rem }
    .metric { padding:.75rem; font-size:.77rem }
    .metric strong { font-size:1.32rem }
    .metric small { font-size:.85rem }
    .switcher .issues { margin-left:0 }
  }
  .more { margin: .75rem 1rem; }
  @media (max-width: 850px) { .metrics { grid-template-columns: 1fr 1fr; } }
  @media(max-width:660px) {
    .table-scroll table { display:block; min-width:0; }
    thead { position:absolute; clip-path:inset(50%); width:1px; height:1px; overflow:hidden }
    tbody { display:block }
    tbody tr { display:flex; flex-wrap:wrap; padding:.9rem; gap:.6rem 1rem; border-bottom:1px solid var(--line) }
    tbody td, tbody td:first-child { padding:0; border:0; min-width:0; white-space:normal; overflow-wrap:anywhere; flex:1 1 25% }
    tbody td:first-child { flex-basis:100% }
    td[data-label]::before { content:attr(data-label); display:block; font-size:.75rem; color:var(--muted) }
    tfoot { display:none }
  }
  .text-button { font-size: .85rem; overflow-wrap: anywhere; }
  td { min-width: 6rem; }
  td:first-child { min-width: 12rem; }
  tfoot { font-weight: 700; background: var(--canvas); }
</style>
