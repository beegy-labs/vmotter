<script>
  import { onMount } from 'svelte';

  const regionPattern = '[a-z0-9](?:(?:[a-z0-9]|-){0,30}[a-z0-9])?';

  let { api, t, defaultRegion, changed } = $props();
  let settings = $state(null);
  let token = $state('');
  let region = $state('');
  let address = $state('');
  let zones = $state([]);
  let zone = $state('');
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');
  let wildcard = $derived(settings?.zone && region.trim() ? `*.${region.trim()}.public.${settings.zone.name}` : '');
  let savedAddress = $derived(settings?.regional_ingress[region.trim()]);

  async function refresh() {
    settings = await api('/api/settings/cloudflare');
  }

  onMount(() => {
    refresh().then(() => {
      region = defaultRegion ?? '';
      address = settings?.regional_ingress[region] ?? '';
    }).catch((failure) => { error = failure.message; });
  });

  async function loadZones() {
    busy = true;
    error = notice = '';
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
    error = notice = '';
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
      notice = 'DNS integration saved.';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }

  async function saveIngress(event) {
    event.preventDefault();
    await writeIngress(address.trim());
  }

  async function writeIngress(newAddress) {
    busy = true;
    error = notice = '';
    try {
      await api(`/api/settings/domains/regions/${encodeURIComponent(region.trim())}`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ address: newAddress })
      });
      await refresh();
      address = settings.regional_ingress[region.trim()] ?? '';
      notice = newAddress ? 'Regional address saved.' : 'Regional address removed.';
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>

{#if error || notice}
  <p class="feedback" class:failed={error} role={error ? 'alert' : 'status'}>{t(error || notice)}</p>
{/if}

{#if settings?.zone}
  <section class="panel">
    <header>
      <div>
        <h2>{t('Regional public addresses')}</h2>
        <p>{t('Set the public gateway address for each region.')}</p>
      </div>
      <button type="button" disabled={busy} onclick={() => refresh().catch((failure) => { error = failure.message; })}>
        {t('Refresh status')}
      </button>
    </header>

    {#if Object.keys(settings.regional_ingress).length}
      <div class="table-scroll">
        <table>
          <thead><tr><th>{t('DNS region')}</th><th>{t('Public IP address')}</th><th>{t('DNS record')}</th><th>{t('Status')}</th><th>{t('Action')}</th></tr></thead>
          <tbody>
            {#each Object.entries(settings.regional_ingress) as [name, ip] (name)}
              {@const record = `*.${name}.public.${settings.zone.name}`}
              <tr>
                <th scope="row">{name}</th>
                <td><code>{ip}</code></td>
                <td><code>{record}</code></td>
                <td>{t(settings.wildcards.includes(record) ? 'DNS published' : 'Pending DNS sync')}</td>
                <td><button type="button" disabled={busy} onclick={() => { region = name; address = ip; }}>{t('Edit')}</button></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}

    <form class="card-body" onsubmit={saveIngress}>
      <div class="fields">
        <label>{t('DNS region')}
          <input bind:value={region} placeholder={defaultRegion || 'seoul'} spellcheck="false" maxlength="32" required
            pattern={regionPattern} title={t('Use a lowercase DNS label for the region.')} disabled={busy} />
        </label>
        <label>{t('Public IP address')}
          <input bind:value={address} placeholder="IPv4 / IPv6" spellcheck="false" maxlength="45" required disabled={busy} />
        </label>
      </div>
      {#if wildcard}
        <p class="dns-record"><span>{t('DNS-only record')}</span><code>{wildcard}</code></p>
      {/if}
      {#if settings.problem}<p role="status">{t(settings.problem)}</p>{/if}
      <div class="actions">
        <button class="primary" type="submit" disabled={busy || !region.trim() || !address.trim()}>{t('Save regional address')}</button>
        {#if savedAddress}
          <button class="danger" type="button" disabled={busy} onclick={() => writeIngress(null)}>{t('Remove regional address')}</button>
        {/if}
      </div>
    </form>
  </section>
{/if}

<section class="panel">
  <header>
    <div>
      <h2>{t('Cloudflare DNS')}</h2>
      {#if settings?.zone}
        <p>{t('Managed public domain')} <strong>public.{settings.zone.name}</strong></p>
      {/if}
    </div>
    {#if settings?.zone}<span class="connected">{t('Connected')}</span>{/if}
  </header>
  {#if settings?.supported}
    <form class="card-body" onsubmit={save}>
      <div class="fields">
        <label>{t('Cloudflare API token')}
          <input type="password" bind:value={token} disabled={busy} autocomplete="new-password" maxlength="256"
            placeholder={settings.zone ? t('Saved token') : undefined} oninput={() => { zones = []; zone = ''; }} />
        </label>
        {#if zones.length}
          <label>{t('Cloudflare domain')}
            <select bind:value={zone} disabled={busy}>
              {#each zones as domain (domain.id)}<option value={domain.id}>{domain.name}</option>{/each}
            </select>
          </label>
        {/if}
      </div>
      <p>{t('Grant Zone Read and DNS Write for the zone you want to use.')}</p>
      <div class="actions">
        <button type="button" onclick={loadZones} disabled={busy || (!token.trim() && !settings.zone)}>{t('Load Cloudflare domains')}</button>
        {#if zones.length}<button class="primary" type="submit" disabled={busy || !zone}>{t('Save DNS integration')}</button>{/if}
      </div>
    </form>
  {:else if settings}
    <div class="card-body"><p>{t('Cloudflare DNS is disabled.')}</p></div>
  {/if}
</section>

<style>
  .panel { overflow: hidden; border: 1px solid #d8e4da; border-radius: .85rem; margin-bottom: 1rem; background: #fff; }
  header { display: flex; align-items: center; justify-content: space-between; gap: 1rem; padding: .95rem 1.2rem; border-bottom: 1px solid #e5ece5; }
  h2, p { margin: 0; }
  h2 { font-size: 1.12rem; }
  p { color: #53695e; }
  .connected { color: #20513c; font-weight: 650; }
  .card-body { display: grid; gap: .8rem; padding: 1.2rem; }
  .fields { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 2fr); gap: 1rem; max-width: 42rem; align-items: end; }
  label { display: grid; gap: .35rem; font-size: .9rem; font-weight: 650; }
  input, select, button { min-height: 2.55rem; border: 1px solid #ccdacf; border-radius: .45rem; padding: .45rem .7rem; background: #fff; color: inherit; font: inherit; }
  input, select { width: 100%; min-width: 0; }
  :is(button, input, select):focus-visible { outline: 2px solid #398467; outline-offset: 2px; }
  button { cursor: pointer; white-space: nowrap; }
  button:hover { background: #eff6ef; }
  button:disabled { opacity: .55; cursor: default; }
  .primary { border-color: #20513c; background: #20513c; color: #f3fbf4; }
  .primary:hover { background: #153b2d; }
  .danger { color: #963b34; }
  .actions { display: flex; flex-wrap: wrap; gap: .5rem; }
  .dns-record { display: flex; align-items: baseline; flex-wrap: wrap; gap: .4rem .8rem; }
  code { color: #142820; overflow-wrap: anywhere; }
  .table-scroll { overflow-x: auto; }
  table { border-collapse: collapse; width: 100%; font-size: .9rem; }
  :is(td, th) { padding: .55rem 1.2rem; text-align: left; border-bottom: 1px solid #e5ece5; }
  thead { background: #f3f6f2; color: #53695e; }
  td button { min-height: 2rem; padding: .25rem .55rem; }
  .feedback { margin-bottom: 1rem; color: #20513c; }
  .failed { color: #963b34; }
  @media (max-width: 620px) {
    .fields { grid-template-columns: 1fr; }
    header { align-items: flex-start; }
  }
</style>
