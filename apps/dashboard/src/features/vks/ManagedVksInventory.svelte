<script>
  import { onMount } from 'svelte';
  import { clusterStateLabel } from './managed-cluster.js';
  import ClusterNodes from './ClusterNodes.svelte';
  import StoredHistory from '../monitoring/StoredHistory.svelte';

  let { api, t } = $props();
  let page = $state(null);
  let search = $state('');
  let filter = $state('');
  let history = $state(false);
  let busy = $state(false);
  let error = $state('');
  let selected = $state(null);
  const observed = $derived(page?.items.find(item => item.id === selected));

  onMount(() => { void load(); });

  async function load(after) {
    if (busy) return;
    busy = true;
    error = '';
    try {
      const query = new URLSearchParams({ history, search: filter });
      if (after) query.set('after', after);
      const nextPage = await api('/api/settings/vks/clusters?' + query);
      page = after ? { items: [...page.items, ...nextPage.items], next: nextPage.next } : nextPage;
    } catch (failure) {
      error = t(failure.message);
    } finally {
      busy = false;
    }
  }

  function apply(event) {
    event.preventDefault();
    filter = search.trim();
    page = null;
    selected = null;
    void load();
  }

  function toggleHistory(event) {
    history = event.currentTarget.checked;
    page = null;
    selected = null;
    void load();
  }
</script>

<section class="panel" aria-busy={busy}>
  <header class="panel-heading">
    <h2>{t('Managed VKS inventory')}</h2>
    <button type="button" class="secondary" onclick={() => load()} disabled={busy}>{t('Refresh')}</button>
  </header>
  <form class="filter-row inventory-filter" onsubmit={apply}>
    <input type="search" maxlength="128" aria-label={t('Search by cluster, user, or region')} placeholder={t('Search by cluster, user, or region')} bind:value={search} />
    <button type="submit" class="secondary" disabled={busy}>{t('Search')}</button>
    <label><input type="checkbox" checked={history} onchange={toggleHistory} disabled={busy} /> {t('Deletion history')}</label>
  </form>
  {#if error}<p class="inventory-filter error" role="alert">{error}</p>{/if}
  {#if page?.items.length}
    <div class="table-scroll adaptive-table-panel">
      <table class="adaptive-table">
        <thead><tr>
          {#each ['Cluster', 'Location', 'Status', 'Ready nodes / target'] as label}
            <th scope="col">{t(label)}</th>
          {/each}
        </tr></thead>
        <tbody>
          {#each page.items as item (item.id)}
            <tr>
              <th scope="row">
                <button type="button" class="secondary" aria-pressed={observed?.id === item.id}
                  onclick={() => { selected = selected === item.id ? null : item.id; }}>{item.name}</button>
                <div class="muted">{item.owner} · Kubernetes {item.version}</div>
                {#if item.created_by && item.created_by !== item.owner}
                  <small>{t('Created by')} · {item.created_by}</small>
                {/if}
              </th>
              <td data-label={t('Location')}>
                {[item.region, ...item.zones].filter(Boolean).join(' / ') || '—'}
                <div class="muted">{item.master_type ? t(item.master_type === 'internal' ? 'Internal VM' : 'Registered machine') : '—'}
                  {#if item.master_state} · {t('vks_host_' + item.master_state)}{/if}
                </div>
                {#if item.vpc}
                  <details>
                    <summary>{t('VPC')}</summary>
                    <div>{item.vpc}</div>
                  </details>
                {/if}
              </td>
              <td data-label={t('Status')}>{t(clusterStateLabel(item.state))}
                {#if item.phase && item.phase !== 'complete'}<div class="muted">{t('vks_phase_' + item.phase)}</div>{/if}
                {#if item.failure}<div class="error">{t(item.failure)}</div>{/if}
                {#if item.failed_workers}<div class="error">{t('Failed')} · {item.failed_workers}</div>{/if}
                {#if item.reclaiming}<div>{t('Reclaiming')} · {item.reclaiming}</div>{/if}
                {#if item.operation_at}<small>{t('Updated')} · {new Date(item.operation_at).toLocaleString()}</small>{/if}
              </td>
              <td data-label={t('Ready nodes / target')}>
                <strong>{item.confirmed_ready ?? '—'} / {item.desired_workers}</strong>
                <details>
                  <summary>{t('Details')}</summary>
                  <div>{t('Reserved nodes')} · {item.reserved_workers}</div>
                  <div>{t('Provisioned nodes')} · {item.provisioned_workers}</div>
                  <div>{t('Recorded ready')} · {item.recorded_ready}</div>
                  <div>{t('Last node observation')} · {item.nodes_observed_at ? new Date(item.nodes_observed_at).toLocaleString() : '—'}</div>
                </details>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if page.next}
      <div class="inventory-filter"><button type="button" class="secondary" onclick={() => load(page.next)} disabled={busy}>{t('Load more')}</button></div>
    {/if}
  {:else if page}
    <p class="empty">{t('No matching managed clusters.')}</p>
  {/if}
</section>
{#if observed}
  {#key observed.id}
    <section class="panel">
      {#if !history}
        <header class="panel-heading"><h2>{observed.name} · {t('Nodes')}</h2></header>
        <div class="inventory-filter">
          <ClusterNodes nodes={observed.nodes} observedAt={observed.nodes_observed_at} {t} />
        </div>
      {/if}
      <header class="panel-heading"><h2>{observed.name} · {t('VKS node history')}</h2></header>
      <StoredHistory {api} {t} kind="vks" clusters={[observed.id]} heading={false} measurements={['cpu', 'memory']} />
    </section>
  {/key}
{/if}

<style>
  .inventory-filter { padding: .75rem 1rem; }
  .inventory-filter label { display: flex; align-items: center; gap: .5rem; }
  .inventory-filter input[type=checkbox] { width: auto; }
</style>
