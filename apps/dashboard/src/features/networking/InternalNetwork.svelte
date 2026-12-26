<script>
  import { onMount, tick } from 'svelte';
  import OwnerSelect from '../identity/OwnerSelect.svelte';
  import { ownerName } from '../identity/resource-owners.js';

  let { api, t, initialVpc = '' } = $props();
  const endpoint = '/api/settings/internal-network';
  const types = [
    ['region', 'Region'],
    ['zone', 'Zone'],
    ['vpc', 'VPC'],
    ['subnet', 'Subnet'],
    ['security_group', 'Security group'],
    ['exclusion', 'Reserved prefix']
  ];

  let inventory = $state(null);
  let panelTitle = $state();
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');
  let quota = $state(null);
  let quotaOwner = $state('default');
  let quotaError = $state('');
  let quotaBusy = $state(false);
  const quotaFields = [
    ['vm_limit', 'instances', 'Virtual machines'], ['vcpu_limit', 'vcpus', 'vCPU'],
    ['memory_mib_limit', 'memory_mib', 'Memory (MiB)'], ['storage_gib_limit', 'storage_gib', 'Storage (GiB)']
  ];
  let registrationOpen = $state(false);
  let kind = $state('region');
  let name = $state('');
  let regionId = $state('');
  let vpcId = $state('');
  let projectId = $state('');
  let zoneId = $state('');
  let prefix = $state('');
  let groupId = $state('');
  let peerId = $state('');
  let direction = $state('ingress');
  let protocol = $state('tcp');
  let destinationPort = $state(443);
  let group = $derived(inventory?.security_groups.find(row => row.id === groupId));
  let peers = $derived(inventory?.security_groups.filter(row => row.vpc_id === group?.vpc_id) ?? []);
  let observedVpc = $derived(inventory?.vpcs.find(row => row.id === initialVpc));
  let shownRegions = $derived(observedVpc
    ? inventory.regions.filter(region => region.id === observedVpc.region_id)
    : inventory?.regions ?? []);
  let vpc = $derived(inventory?.vpcs.find(row => row.id === vpcId));
  let zones = $derived(inventory?.zones.filter(row => row.region_id === vpc?.region_id) ?? []);

  function resourceName(rows, id) {
    return rows.find(row => row.id === id)?.name ?? '—';
  }

  async function refresh() {
    busy = true;
    error = '';
    try {
      inventory = await api(endpoint);
      if (inventory.owners.length === 1) projectId = inventory.owners[0].id;
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function register(event) {
    event.preventDefault();
    busy = true;
    error = '';
    notice = '';
    const payload = { kind };
    if (kind !== 'exclusion') payload.name = name.trim();
    if (kind === 'zone' || kind === 'vpc') payload.region_id = regionId;
    if (kind === 'vpc') payload.project_id = projectId;
    if (kind === 'subnet' || kind === 'security_group') payload.vpc_id = vpcId;
    if (kind === 'subnet') payload.zone_id = zoneId;
    if (kind === 'subnet' || kind === 'exclusion') payload.prefix = prefix.trim();
    try {
      await api(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload)
      });
      name = '';
      prefix = '';
      registrationOpen = false;
      notice = 'Resource registered.';
      await refresh();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function changeRule(rule, enabled) {
    busy = true;
    error = '';
    const { group_id, peer_id, direction, protocol, port } = rule;
    try {
      await api(endpoint + '/security-group-rules', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ group_id, peer_id, direction, protocol, port, enabled })
      });
      await refresh();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function reserveVni(subnet) {
    busy = true;
    error = '';
    try {
      await api(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ kind: 'reserve_vni', subnet_id: subnet.id })
      });
      await refresh();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function downloadCiliumProfile(subnet) {
    return downloadVpcArtifact('/api/settings/vks-network/' + encodeURIComponent(subnet.id) + '/bundle', 'vmotter-vks-' + subnet.id);
  }

  async function downloadVpcArtifact(path, filename) {
    busy = true;
    error = '';
    try {
      const profile = await api(path);
      const url = URL.createObjectURL(new Blob([JSON.stringify(profile, null, 2) + '\n'], { type: 'application/json' }));
      const link = document.createElement('a');
      link.href = url;
      link.download = filename + '.json';
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function loadQuota(owner = quotaOwner) {
    quota = null;
    quotaError = '';
    if (!owner) return;
    quotaBusy = true;
    try {
      quota = await api('/api/settings/project-quota/' + encodeURIComponent(owner));
    } catch (failure) {
      quotaError = failure.message;
    } finally {
      quotaBusy = false;
    }
  }

  async function saveQuota(event) {
    event.preventDefault();
    quotaBusy = true;
    quotaError = '';
    try {
      await api('/api/settings/project-quota/' + encodeURIComponent(quotaOwner), {
        method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(quota.limits)
      });
      await loadQuota();
    } catch (failure) {
      quotaError = failure.message;
    } finally {
      quotaBusy = false;
    }
  }

  onMount(() => {
    void refresh().then(async () => {
      if (observedVpc) {
        vpcId = initialVpc;
        kind = 'subnet';
        groupId = inventory.security_groups.find(row => row.vpc_id === initialVpc)?.id ?? '';
        await tick();
        panelTitle?.focus();
      }
    });
  });
</script>

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2 tabindex="-1" bind:this={panelTitle}>{observedVpc ? t('Internal network') + ' · ' + observedVpc.name : t('Internal network')}</h2>
    <div class="action-list">
      {#if observedVpc?.vks_policy_available}
        <button class="secondary" type="button" disabled={busy} onclick={() => downloadVpcArtifact(`/api/settings/vks-vpcs/${encodeURIComponent(observedVpc.id)}/bundle`, `vmotter-vks-policy-${observedVpc.id}`)}>{t('Download VKS network policies')}</button>
      {/if}
      <button class="secondary" type="button" onclick={refresh} disabled={busy}>{t('Refresh')}</button>
    </div>
  </div>
  <div class="panel-body">
    {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
    {#if notice}<p class="notice" role="status">{t(notice)}</p>{/if}
    {#if inventory}
      {#if !inventory.placement_enabled}<p class="muted">{t('Registered subnets are available for planning. VM placement is disabled.')}</p>{/if}
      <details class="network-editor" ontoggle={(event) => { if (event.currentTarget.open && !quota) void loadQuota(); }}>
        <summary>{t('Compute limits')}</summary>
        <OwnerSelect owners={inventory.owners} {t} bind:value={quotaOwner} disabled={quotaBusy}
          onchange={event => loadQuota(event.currentTarget.value)} />
        {#if quotaError}<p class="error" role="alert">{t(quotaError)}</p>{/if}
        {#if quota}
          <form onsubmit={saveQuota}>
            <fieldset class="resource-fields" disabled={quotaBusy}>
              {#each quotaFields as [field, allocated, label]}
                <label>{t(label)}
                  <input type="number" min="0" step="1" placeholder={t('Unlimited')} bind:value={quota.limits[field]} />
                  <small>{t('Allocated')} · {quota.allocated[allocated]}</small>
                </label>
              {/each}
              <button class="primary" type="submit">{t('Save')}</button>
            </fieldset>
          </form>
        {/if}
      </details>
      <div class="network-regions">
        {#each shownRegions as region (region.id)}
          {@const regionZones = inventory.zones.filter(row => row.region_id === region.id)}
          {@const networks = inventory.vpcs.filter(row => row.region_id === region.id && (!observedVpc || row.id === observedVpc.id))}
          <section class="network-region" aria-label={region.name}>
            <div class="region-heading">
              <div><small>{t('Region')}</small><h3>{region.name}</h3></div>
              <div class="zone-list" aria-label={t('Zones')}>
                <small>{t('Zones')}</small>
                {#each regionZones as zone (zone.id)}<span class="pill">{zone.name}</span>
                {:else}<span class="muted">—</span>{/each}
              </div>
            </div>
            {#if networks.length}
              <div class="table-scroll">
                <table class="admin-table" role={'table'}>
                  <thead role={'rowgroup'}><tr role={'row'}>
                    {#each ['VPC', 'Subnet', 'IPv4 prefix', 'VXLAN VNI', 'IPs awaiting release'] as label}
                      <th role={'columnheader'} scope="col">{t(label)}</th>
                    {/each}
                  </tr></thead>
                  <tbody role={'rowgroup'}>
                    {#each networks as network (network.id)}
                      {#each inventory.subnets.filter(row => row.vpc_id === network.id) as subnet (subnet.id)}
                        <tr role={'row'}>
                          <th role={'rowheader'} scope="row">{ownerName(inventory.owners, network.project_id, t)} / {network.name}</th>
                          <td role={'cell'} data-label={t('Subnet')}>{subnet.name}
                            <small>{t('Zone')} · {resourceName(regionZones, subnet.zone_id)}</small>
                          </td>
                          <td role={'cell'} data-label={t('IPv4 prefix')}><code>{subnet.prefix}</code>
                            {#if subnet.external_dhcp}<small>{t('External DHCP')}</small>{/if}
                          </td>
                          <td role={'cell'} data-label={t('VXLAN VNI')}>
                            {#if subnet.vni}
                              <code>{subnet.vni}</code>
                              {#if subnet.vks_profile_available}
                                <button class="secondary" type="button" disabled={busy} onclick={() => downloadCiliumProfile(subnet)}>{t('Download Cilium profile')}</button>
                              {/if}
                            {:else if !subnet.external_dhcp}
                              <button class="secondary" type="button" disabled={busy} onclick={() => reserveVni(subnet)}>{t('Reserve VNI')}</button>
                            {:else}—{/if}
                          </td>
                          <td role={'cell'} data-label={t('IPs awaiting release')}>{subnet.pending_address_releases ?? '—'}</td>
                        </tr>
                      {:else}
                        <tr role={'row'}><th role={'rowheader'} scope="row">{ownerName(inventory.owners, network.project_id, t)} / {network.name}</th><td role={'cell'} colspan="4" class="muted">{t('No subnets registered.')}</td></tr>
                      {/each}
                    {/each}
                  </tbody>
                </table>
              </div>
            {:else}
              <p class="region-empty muted">{t('No VPCs registered.')}</p>
            {/if}
          </section>
        {:else}
          <p class="muted">{t('No regions registered.')}</p>
        {/each}
      </div>
      <details class="network-editor" bind:open={registrationOpen}>
        <summary>{t('Register network resource')}</summary>
        <form onsubmit={register}>
          <fieldset class="resource-fields" disabled={busy}>
            <label>{t('Resource type')}
              <select bind:value={kind}>
                {#each types as [value, label] (value)}
                  <option {value}>{t(label)}</option>
                {/each}
              </select>
            </label>
            {#if kind !== 'exclusion'}
              <label>{t('Name')} <input bind:value={name} required /></label>
            {/if}
            {#if kind === 'zone' || kind === 'vpc'}
              <label>{t('Region')}
                <select bind:value={regionId} required>
                  <option value="">{t('Select')}</option>
                  {#each inventory.regions as row (row.id)}<option value={row.id}>{row.name}</option>{/each}
                </select>
              </label>
            {/if}
            {#if kind === 'vpc'}
              <OwnerSelect owners={inventory.owners} {t} bind:value={projectId} disabled={busy} />
            {/if}
            {#if kind === 'subnet' || kind === 'security_group'}
              <label>{t('VPC')}
                <select bind:value={vpcId} onchange={() => { zoneId = ''; }} required>
                  <option value="">{t('Select')}</option>
                  {#each inventory.vpcs as row (row.id)}
                    <option value={row.id}>{ownerName(inventory.owners, row.project_id, t)} / {resourceName(inventory.regions, row.region_id)} / {row.name}</option>
                  {/each}
                </select>
              </label>
            {/if}
            {#if kind === 'subnet'}
              <label>{t('Zone')}
                <select bind:value={zoneId} required>
                  <option value="">{t('Select')}</option>
                  {#each zones as row (row.id)}<option value={row.id}>{row.name}</option>{/each}
                </select>
              </label>
            {/if}
            {#if kind === 'subnet' || kind === 'exclusion'}
              <label>{t('IPv4 prefix')} <input bind:value={prefix} placeholder="10.64.0.0/24" required /></label>
            {/if}
            <button class="primary" type="submit">{t('Register')}</button>
          </fieldset>
        </form>
      </details>
      {#if inventory.security_groups.length}
        <details class="network-editor">
          <summary>{t('Planned security rules')}</summary>
          <form onsubmit={(event) => {
            event.preventDefault();
            void changeRule({group_id: groupId, peer_id: peerId, direction, protocol, port: destinationPort}, true);
          }}>
            <fieldset class="resource-fields" disabled={busy}>
              <label>{t('Security group')}
                <select bind:value={groupId} onchange={() => { peerId = ''; }} required>
                  <option value="">{t('Select')}</option>
                  {#each inventory.security_groups as row (row.id)}
                    {@const network = inventory.vpcs.find(vpc => vpc.id === row.vpc_id)}
                    <option value={row.id}>{resourceName(inventory.regions, network?.region_id)} / {network?.name} / {row.name}</option>
                  {/each}
                </select>
              </label>
              <label>{t('Peer security group')}
                <select bind:value={peerId} required>
                  <option value="">{t('Select')}</option>
                  {#each peers as row (row.id)}<option value={row.id}>{row.name}</option>{/each}
                </select>
              </label>
              <label>{t('Direction')}
                <select bind:value={direction}>
                  <option value="ingress">{t('Inbound')}</option>
                  <option value="egress">{t('Outbound')}</option>
                </select>
              </label>
              <label>{t('Protocol')}
                <select bind:value={protocol}><option value="tcp">TCP</option><option value="udp">UDP</option></select>
              </label>
              <label>{t('Destination port')} <input type="number" min="1" max="65535" bind:value={destinationPort} required /></label>
              <button class="primary" type="submit">{t('Register')}</button>
            </fieldset>
          </form>
          <ul class="security-rules">
            {#each inventory.security_group_rules.filter(rule => rule.group_id === groupId) as rule}
              <li>
                {t(rule.direction === 'ingress' ? 'Inbound' : 'Outbound')} ·
                {resourceName(inventory.security_groups, rule.peer_id)} · {rule.protocol.toUpperCase()} {rule.port}
                <button class="secondary" type="button" disabled={busy} onclick={() => changeRule(rule, false)}>{t('Remove')}</button>
              </li>
            {/each}
          </ul>
        </details>
      {/if}
      {#if inventory.exclusions.length}
        <p class="muted">{t('Reserved prefixes')} · {inventory.exclusions.join(', ')}</p>
      {/if}
    {:else if busy}
      <p class="muted" role="status">{t('Loading…')}</p>
    {/if}
  </div>
</section>

<style>
  .panel-body { display: grid; gap: .9rem; padding: 1rem; }
  .network-regions { display: grid; gap: .8rem; }
  .network-region { min-width: 0; overflow: hidden; border: 1px solid var(--line); border-radius: .55rem; }
  .region-heading { display: flex; justify-content: space-between; align-items: start; flex-wrap: wrap; gap: .45rem .75rem; padding: .7rem .85rem; }
  .region-heading h3 { margin: 0; font-size: 1rem; }
  .zone-list { display: flex; flex-wrap: wrap; align-items: center; gap: .35rem; }
  .region-empty { margin: .25rem .85rem .8rem; }
  .network-editor { min-width: 0; border: 1px solid var(--line); border-radius: .55rem; }
  .network-editor summary { padding: .7rem .85rem; font-weight: 680; cursor: pointer; }
  .network-editor[open] summary { border-bottom: 1px solid var(--line); }
  .resource-fields { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(100%, 10rem), 1fr)); align-items: end; gap: .7rem; min-width: 0; margin: 0; padding: .8rem .85rem; border: 0; }
  .resource-fields label { min-width: 0; }
  .resource-fields button { justify-self: start; }
  .security-rules { display: grid; gap: .45rem; padding: 0 .85rem; margin: 0; list-style: none; }
  .security-rules li { display: flex; flex-wrap: wrap; justify-content: space-between; align-items: center; gap: .55rem; padding-bottom: .6rem; }
</style>
