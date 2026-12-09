<script>
  import { onMount } from 'svelte';

  let { api, t, changed } = $props();
  let settings = $state(null);
  let token = $state('');
  let region = $state('');
  let address = $state('');
  let zones = $state([]);
  let zone = $state('');
  let busy = $state(false);
  let error = $state('');

  async function refresh() {
    settings = await api('/api/settings/cloudflare');
  }

  onMount(() => {
    refresh().catch((failure) => { error = failure.message; });
  });

  async function loadZones() {
    busy = true;
    error = '';
    zones = [];
    zone = '';
    try {
      zones = await api('/api/settings/cloudflare/zones', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token: token.trim() || undefined })
      });
      zone = zones.find((entry) => entry.id === settings.zone?.id)?.id ?? zones[0]?.id ?? '';
      if (!zone) error = 'No active Cloudflare zones were found.';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function save(event) {
    event.preventDefault();
    busy = true;
    error = '';
    try {
      await api('/api/settings/cloudflare', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ zone_id: zone, token: token.trim() || undefined })
      });
      token = '';
      zones = [];
      zone = '';
      await refresh();
      await changed();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
  async function saveIngress(event) {
    event.preventDefault();
    busy = true;
    error = '';
    try {
      await api(`/api/settings/domains/regions/${encodeURIComponent(region.trim())}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ address: address.trim() || null })
      });
      await refresh();
      region = '';
      address = '';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>

<section class="panel">
  <div class="panel-heading"><h2>{t('Cloudflare DNS')}</h2></div>
  <div class="dns-settings">
    {#if error}<p role="alert">{t(error)}</p>{/if}
    {#if settings?.supported}
      {#if settings.zone}
        <p>{t('Managed public domain')} <strong>public.{settings.zone.name}</strong></p>
        {#if settings.problem}<p role="status">{t(settings.problem)}</p>{/if}
        <button class="secondary" type="button" disabled={busy} onclick={() => refresh().catch((failure) => { error = failure.message; })}>
          {t('Refresh status')}
        </button>
        <p class="muted">{t('Published records: {count}', { count: settings.linked })}</p>
        {#if settings.wildcards.length}
          <ul aria-label={t('Published regional wildcards')}>
            {#each settings.wildcards as wildcard (wildcard)}<li class="dns-name">{wildcard}</li>{/each}
          </ul>
        {/if}
      {/if}
      <form onsubmit={save}>
        <label>{t('Cloudflare API token')}
          <input type="password" bind:value={token} disabled={busy} autocomplete="new-password" maxlength="256"
            placeholder={settings.zone ? t('Saved token') : undefined} oninput={() => { zones = []; zone = ''; }} />
        </label>
        <p class="muted">{t('Grant Zone Read and DNS Write for the zone you want to use.')}</p>
        <button class="secondary" type="button" onclick={loadZones} disabled={busy || (!token.trim() && !settings.zone)}>
          {t('Load Cloudflare domains')}
        </button>
        {#if zones.length}
          <label>{t('Cloudflare domain')}
            <select bind:value={zone} disabled={busy}>
              {#each zones as domain (domain.id)}<option value={domain.id}>{domain.name}</option>{/each}
            </select>
          </label>
          <button class="primary" type="submit" disabled={busy || !zone}>{t('Save DNS integration')}</button>
        {/if}
      </form>
      {#if settings.zone}
        <h3>{t('Regional public addresses')}</h3>
        {#if Object.keys(settings.regional_ingress).length}
          <ul aria-label={t('Regional public addresses')}>
            {#each Object.entries(settings.regional_ingress) as [name, ip] (name)}
              <li><button class="secondary" type="button" disabled={busy} onclick={() => { region = name; address = ip; }}>
                {name} · {ip}
              </button></li>
            {/each}
          </ul>
        {/if}
        <form onsubmit={saveIngress}>
          <label>{t('DNS region')}
            <input bind:value={region} placeholder="seoul" spellcheck="false" maxlength="32" required
              pattern="[a-z0-9]([a-z0-9\-]{0,30}[a-z0-9])?" disabled={busy} />
          </label>
          <label>{t('Public IP address')}
            <input bind:value={address} spellcheck="false" maxlength="45" disabled={busy} />
          </label>
          <p class="muted">{t('A public IP creates a DNS-only wildcard for the region. Clear the address to remove it.')}</p>
          <button class="primary" type="submit" disabled={busy || !region.trim() || (!address.trim() && !settings.regional_ingress[region.trim()])}>
            {t('Save regional address')}
          </button>
        </form>
        <p class="muted">{t('VM records are published after the edge applies a public SSH route.')}</p>
      {/if}
    {:else if settings}
      <p>{t('Cloudflare DNS is disabled.')}</p>
    {/if}
  </div>
</section>

<style>
  .dns-settings { display: grid; justify-items: start; gap: 0.65rem; padding: 1.25rem; }
  form { display: grid; gap: 0.7rem; width: min(100%, 32rem); }
  button { justify-self: start; }
  p, ul, h3 { margin: 0; }
</style>
