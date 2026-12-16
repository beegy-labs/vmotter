<script>
  import { installationRoles } from "../../shared/observability/installation-roles.js";
  import { observationLabels } from "../../shared/observability/observation.js";
  import HostCapacity from './HostCapacity.svelte';
  import { tick } from 'svelte';
  import { formatMebibytes } from '../../shared/format/format-metrics.js';
  let { inventory, t, openHosts, region, showNetwork = true } = $props();
  const roles = { ...installationRoles, postgresql: 'PostgreSQL', clickhouse: 'ClickHouse', collector: 'OTel Collector' };
  const labels = ['Physical server', 'Location', 'Node collection status', 'Available capacity', 'VM allocations'];
  let detailsDialog = $state(null);
  let location = $state('');
  let roleFilter = $state('');
  let query = $state('');
  let selected = $state('');
  let page = $state(0);
  const pageSize = 25;
  let locations = $derived([...new Set((inventory?.servers ?? []).map(server => server.region).filter(Boolean))].sort());
  let availableRoles = $derived([...new Set((inventory?.servers ?? []).flatMap(server => server.roles))].sort());
  let visible = $derived((inventory?.servers ?? []).filter(server =>
    (!location || server.region === location) && (!roleFilter || server.roles.includes(roleFilter)) &&
    [server.name, server.region, server.zone, server.site, server.worker_name]
      .some(value => value?.toLowerCase().includes(query.trim().toLowerCase()))));
  let pageCount = $derived(Math.max(1, Math.ceil(visible.length / pageSize)));
  let currentPage = $derived(Math.min(page, pageCount - 1));
  let rows = $derived(visible.slice(currentPage * pageSize, (currentPage + 1) * pageSize));
  let detail = $derived(rows.find(server => server.id === selected));
  async function showDetails(id) {
    selected = id;
    await tick();
    if (!detailsDialog.open) detailsDialog.showModal();
  }

  const count = n => n == null ? '—' : n.toLocaleString();
</script>

<section class="panel">
  <div class="panel-heading">
    <h2>{t('Physical servers')} · {count(inventory?.servers.length)}</h2>
  </div>
  {#if !inventory}
    <p role="status">{t('Inventory unavailable')}</p>
  {:else if !inventory.servers.length}
    <p class="muted">{t('No physical servers registered in this scope.')}</p>
  {:else}
    <div class="metal-filters">
      <label>{t('Search physical servers')}
        <input type="search" bind:value={query} oninput={() => { page = 0; }} />
      </label>
      {#if locations.length > 1}
        <label>{t('Region')}
          <select bind:value={location} onchange={() => { page = 0; }}>
            <option value="">{t('All regions')}</option>
            {#each locations as name (name)}<option value={name}>{name}</option>{/each}
          </select>
        </label>
      {/if}
      <label>{t('Role')}
        <select bind:value={roleFilter} onchange={() => { page = 0; }}>
          <option value="">{t('All')}</option>
          {#each availableRoles as role (role)}<option value={role}>{t(roles[role] ?? role)}</option>{/each}
        </select>
      </label>
      <small>{visible.length.toLocaleString()} / {inventory.servers.length.toLocaleString()}</small>
    </div>
    {#if !visible.length}<p class="muted">{t('No physical servers match the search.')}</p>{/if}
    <div class="table-scroll">
      <table class="admin-table" role={'table'}>
        <thead role={'rowgroup'}><tr role={'row'}>
          {#each labels as label}<th role={'columnheader'} scope="col">{t(label)}</th>{/each}
        </tr></thead>
        <tbody role={'rowgroup'}>
          {#each rows as server (server.id)}
            {@const state = server.observation?.state}
            {@const capacity = state === 'current' ? server.observation.capacity : null}
            {@const vm = server.allocation}
            <tr role={'row'}>
              <td role={'cell'} data-label={t(labels[0])}>
                <button class="text-button" type="button" aria-haspopup="dialog" onclick={() => showDetails(server.id)}>{server.name}</button>
                <small>{server.roles.map(role => t(roles[role] ?? role)).join(' · ')}</small>
              </td>
              <td role={'cell'} data-label={t(labels[1])}>{[server.region,server.zone,server.site].filter(Boolean).join(' / ') || '—'}</td>
              <td role={'cell'} data-label={t(labels[2])}>
                {#if server.worker_name}
                  <button class="text-button" type="button" onclick={() => openHosts(region)}>{server.worker_name}</button>
                  <small>{t(observationLabels[state] ?? 'Unverified')}</small>
                {:else}
                  {t('Outside compute pool')}
                {/if}
              </td>
              <td role={'cell'} data-label={t(labels[3])}>
                {#if capacity}
                  {count(capacity.available_vcpus)} / {count(capacity.allocatable_vcpus)} vCPU
                  <small>{formatMebibytes(capacity.available_memory_mib)} RAM</small>
                {:else}—{/if}
              </td>
              <td role={'cell'} data-label={t(labels[4])}>
                {#if server.worker_name}
                  VM {count(vm?.instances ?? 0)} · VKS {count(vm?.workers ?? 0)} · {t('Monitoring')} {count(vm?.monitoring ?? 0)}
                  <small>{t('Virtual disk size')} · {count(vm?.disk_gib ?? 0)} GiB</small>
                {:else}—{/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if pageCount > 1}
      <div class="pagination">
        <button class="secondary" type="button" disabled={currentPage === 0} onclick={() => { page = currentPage - 1; selected = ''; }}>{t('Previous')}</button>
        <span>{currentPage + 1} / {pageCount}</span>
        <button class="secondary" type="button" disabled={currentPage + 1 === pageCount} onclick={() => { page = currentPage + 1; selected = ''; }}>{t('Next')}</button>
      </div>
    {/if}
  {/if}
</section>
<dialog class="metal-detail" bind:this={detailsDialog} aria-labelledby="metal-title" onclose={() => { selected = ''; }}>
  {#if detail}
    <div class="metal-detail-title">
      <div><h2 id="metal-title">{detail.name}</h2>
        <small>{detail.roles.map(role => t(roles[role] ?? role)).join(' · ')}</small>
      </div>
      <button class="secondary" type="button" onclick={() => detailsDialog.close()}>{t('Close')}</button>
    </div>
    <p>{t('Location')} · {[detail.region, detail.zone, detail.site].filter(Boolean).join(' / ') || '—'}</p>
    {#if detail.worker_name}
      <HostCapacity observation={detail.observation} {t} />
    {:else}
      <p>{t('Outside compute pool')}</p>
    {/if}
  {/if}
</dialog>
{#if showNetwork && inventory?.external}
  {@const pool = inventory.external}
  <section class="panel">
    <div class="panel-heading"><h2>{t('External DHCP')} · {pool.vpc} / {pool.subnet}</h2></div>
    <div class="dhcp">
      <span>{pool.region} / {pool.zone} · <strong>{pool.prefix}</strong></span>
      {#if pool.matched}
        <span>{t('Free leases / pool size')} · <strong>{count(pool.free)} / {count(pool.addresses)}</strong></span>
      {:else}
        <span class="error">{t('Guest network differs from registration.')}</span>
      {/if}
      <small>{t('Address allocation stays with the existing DHCP server.')}</small>
    </div>
  </section>
{/if}
<style>
  .metal-filters { display: flex; flex-wrap: wrap; align-items: end; gap: .75rem; padding: 1rem; border-bottom: 1px solid var(--line); }
  .metal-filters label:first-child { flex: 1 1 13rem; max-width: 25rem; }
  .metal-filters small { margin-inline-start: auto; align-self: center; }
  .pagination { display: flex; flex-wrap: wrap; align-items: center; gap: .75rem; padding: 1rem; }
  .metal-detail { width: min(36rem, calc(100% - 1.5rem)); padding: 1.25rem; }
  .metal-detail-title { display: flex; justify-content: space-between; align-items: start; gap: .75rem; margin-bottom: 1rem; }
  .metal-detail-title h2 { overflow-wrap: anywhere; }
  .metal-detail p { padding:0; overflow-wrap:anywhere }
  .dhcp { display:flex; flex-wrap:wrap; gap: .75rem 1.5rem; align-items:baseline; padding:1rem; }
  p { padding:0 1rem; }
  td small { display:block; margin-top:.25rem; }
</style>
