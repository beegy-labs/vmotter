<script>
  import { onMount } from 'svelte';

  let { api, t } = $props();
  let status = $state(null);
  let busy = $state(false);
  let failed = $state(false);
  let editing = $state(false);
  let error = $state('');
  let saved = $state(false);
  let draft = $state({ gatewayHost: '', gateway: '', prefix: 24, rangeStart: '', rangeEnd: '' });

  function edit() {
    const current = status?.settings;
    draft = {
      gatewayHost: current?.gateway_host ?? '',
      gateway: current?.gateway ?? '',
      prefix: current?.prefix ?? 24,
      rangeStart: current?.dhcp_range?.[0] ?? '',
      rangeEnd: current?.dhcp_range?.[1] ?? '',
    };
    error = '';
    saved = false;
    editing = true;
  }

  async function refresh() {
    busy = true;
    failed = false;
    try {
      status = await api('/api/settings/guest-network');
    } catch {
      failed = true;
    } finally {
      busy = false;
    }
  }

  async function save(event) {
    event.preventDefault();
    const start = draft.rangeStart.trim();
    const end = draft.rangeEnd.trim();
    if (Boolean(start) !== Boolean(end)) {
      error = 'Enter both DHCP range endpoints or leave both blank.';
      return;
    }
    busy = true;
    error = '';
    try {
      status = await api('/api/settings/guest-network', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          management: 'external',
          gateway_host: draft.gatewayHost.trim(),
          gateway: draft.gateway.trim(),
          prefix: draft.prefix,
          dhcp_range: start ? [start, end] : null,
        }),
      });
      editing = false;
      saved = true;
    } catch (failure) {
      error = failure.status === 422 ? 'Enter valid IPv4 addresses for the gateway and the DHCP range.' : failure.message;
    } finally {
      busy = false;
    }
  }

  onMount(() => { void refresh(); });
</script>

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('Guest network')}</h2>
    <div class="action-list">
      <button class="secondary" type="button" onclick={refresh} disabled={busy || editing}>{t('Refresh')}</button>
      {#if status?.registration_available && !editing && !failed}
        <button class="secondary" type="button" onclick={edit} disabled={busy}>
          {t(status.settings ? 'Edit registration' : 'Register existing network')}
        </button>
      {/if}
    </div>
  </div>
  <div class="panel-body">
    {#if failed}
      <p role="alert">{t('Could not read the guest network status.')}</p>
    {:else if status?.settings}
      <dl class="network-details">
        <dt>{t('Management mode')}</dt>
        <dd>{t(status.settings.management === 'shared' ? 'Shared internet' : 'Managed externally')}</dd>
        <dt>{t('Gateway')}</dt>
        <dd>{status.settings.gateway_host} · {status.settings.gateway}</dd>
        <dt>{t('Guest subnet')}</dt>
        <dd>{status.subnet}</dd>
        {#if status.dns_suffix}
          <dt>{t('Private DNS')}</dt>
          <dd>private.{status.dns_suffix}</dd>
        {/if}
        <dt>{t('Available DHCP addresses')}</dt>
        <dd>{status.available_leases ?? t('Unknown')}</dd>
      </dl>
    {:else if status}
      <p>{t('No guest network is registered.')}</p>
    {/if}
    {#if !failed && status?.lease_file_readable === false}
      <p role="status">{t('The DHCP lease file could not be read.')}</p>
    {/if}
    {#if saved}<p class="notice" role="status">{t('Guest network registration saved.')}</p>{/if}
  </div>
  {#if editing}
    <form class="create-form domain-form" onsubmit={save}>
      <p class="muted">{t('Registers an existing network for display. Changes to DHCP, DNS and routing are managed separately.')}</p>
      <label>{t('Gateway host')}<input bind:value={draft.gatewayHost} maxlength="253" required disabled={busy} /></label>
      <label>{t('Gateway IPv4 address')}<input bind:value={draft.gateway} maxlength="15" placeholder="172.29.40.1" required disabled={busy} /></label>
      <label>{t('Subnet prefix length')}<input type="number" bind:value={draft.prefix} min="8" max="30" required disabled={busy} /></label>
      <label>{t('First DHCP address')}<input bind:value={draft.rangeStart} maxlength="15" disabled={busy} /></label>
      <label>{t('Last DHCP address')}<input bind:value={draft.rangeEnd} maxlength="15" disabled={busy} /></label>
      {#if error}<p class="error" role="alert">{t(error)}</p>{/if}
      <div class="action-list">
        <button class="secondary" type="button" onclick={() => (editing = false)} disabled={busy}>{t('Cancel')}</button>
        <button class="primary" type="submit" disabled={busy}>{t('Save')}</button>
      </div>
    </form>
  {/if}
</section>

<style>
  .panel-body { padding: 1rem 1.25rem; }
  .network-details { display: grid; grid-template-columns: max-content minmax(0, 1fr); gap: .6rem 1rem; margin: 0; }
  .network-details dd { margin: 0; overflow-wrap: anywhere; }
  @media (max-width: 480px) {
    .network-details { grid-template-columns: 1fr; gap: .3rem; }
    .network-details dd { margin-bottom: .45rem; }
  }
</style>
