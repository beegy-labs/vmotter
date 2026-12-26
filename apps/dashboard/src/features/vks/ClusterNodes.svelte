<script>
  let { nodes, observedAt, t, remove = null, busy = false } = $props();
  const states = {
    awaiting_host: 'Awaiting placement', provisioning: 'Provisioning in progress', joining: 'Joining',
    ready: 'Ready', not_ready: 'Not ready', unknown: 'Observation unavailable',
    failed: 'Failed', reclaiming: 'Reclaiming',
  };
  const ready = $derived(nodes.filter(node => node.state === 'ready').length);
  const unknown = $derived(nodes.some(node => node.state === 'unknown'));
</script>

{#if nodes.length}
  <div class="node-summary">
    <strong>{t('Ready nodes')} · {unknown ? '—' : ready} / {nodes.length}</strong>
    <span class="muted">{t('Last node observation')} · {observedAt ? new Date(observedAt).toLocaleString() : '—'}</span>
  </div>
  <div class="table-scroll adaptive-table-panel">
    <table class="adaptive-table">
      <thead><tr>
        <th scope="col">{t('Node')}</th>
        <th scope="col">{t('Zone')} · {t('Private IP')}</th>
        <th scope="col">{t('Size')}</th>
        <th scope="col">{t('Status')}</th>
        {#if remove}<th scope="col">{t('Actions')}</th>{/if}
      </tr></thead>
      <tbody>
        {#each nodes as node (node.id)}
          <tr>
            <th scope="row">
              <details>
                <summary><code>{node.name.slice(0, 10)}…{node.name.slice(-4)}</code></summary>
                <code class="full-name">{node.name}</code>
                <span class="muted">{node.release_id}</span>
                <span class="muted">{t('Root disk')} · {node.root_disk_gib} GiB</span>
                <span class="muted">{t('Data disk')} · {node.data_disk_gib} GiB</span>
                <span class="muted">{new Date(node.created_at).toLocaleString()}</span>
              </details>
              <span class="muted">Kubernetes {node.version}</span>
            </th>
            <td data-label={t('Zone') + ' · ' + t('Private IP')}>
              {node.zone}
              <code class="address">{node.private_ip ?? '—'}</code>
            </td>
            <td data-label={t('Size')}>{node.vcpus} vCPU · {node.memory_mib / 1024} GiB</td>
            <td data-label={t('Status')}>
              <strong class:ready={node.state === 'ready'} class:error={node.state === 'failed' || node.state === 'not_ready'}>
                {t(states[node.state] ?? 'Unknown')}
              </strong>
              {#if node.blocked}<span class="error">{t('Needs attention')}</span>{/if}
              {#if !node.release_enabled}<span class="muted">{t('Node image disabled')}</span>{/if}
            </td>
            {#if remove}
              <td data-label={t('Actions')}>
                {#if node.state !== 'reclaiming'}
                  <button type="button" class="quiet danger-text" disabled={busy} aria-label={t('Remove node') + ' · ' + node.name}
                    onclick={() => remove(node)}>{t('Delete')}</button>
                {:else}—{/if}
              </td>
            {/if}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{:else}
  <p class="muted">{t('No nodes in this cluster.')}</p>
{/if}

<style>
  .node-summary { display: flex; flex-wrap: wrap; align-items: baseline; justify-content: space-between; gap: .5rem; margin-bottom: .75rem; }
  .node-summary .muted { font-size: .875rem; }
  .full-name, span, .address { display: block; margin-top: .2rem; overflow-wrap: anywhere; }
  .full-name { max-width: 28rem; }
  .ready { color: var(--accent, #126454); }
  summary { cursor: pointer; }
  summary code { white-space: nowrap; }
  th[scope=row] { text-align: start; }
  p { margin: .75rem 0; }
</style>
