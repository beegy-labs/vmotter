<script>
  import { onMount, tick } from 'svelte';
  let { api, t } = $props();
  const path = '/api/settings/vks/quotas';
  const scopes = { global: 'System-wide', user: 'User', project: 'Resource owner', region: 'Region', vpc: 'VPC', zone: 'Zone' };
  let report = $state(null);
  let busy = $state(false);
  let error = $state('');
  let dialog;
  let globalQuota = $derived(report?.policies.find(row => row.scope === 'global'));
  let policies = $derived(report?.policies ?? []);
  let zones = $derived(policies.filter(row => row.scope === 'zone' && row.target));
  let users = $derived(policies.filter(row => row.scope === 'user' && row.target));
  let userDefault = $derived(policies.find(row => row.scope === 'user' && !row.target));
  let zoneDefault = $derived(policies.find(row => row.scope === 'zone' && !row.target));
  let legacy = $derived(policies.filter(row => isLegacy(row) && row.configured_maximum != null));
  let search = $state('');
  let editing = $state(null);
  let maximum = $state('');
  let reason = $state('');
  let visibleUsers = $derived(users.filter(row => label(row).toLowerCase().includes(search.trim().toLowerCase())));

  function isLegacy(row) {
    return ['region', 'project', 'vpc'].includes(row.scope);
  }

  function findPolicy(change) {
    return policies.find(row => row.scope === change.scope && row.target === change.target);
  }

  let newValue = $derived(maximum === '' || maximum === undefined ? null : Number(maximum));
  let valid = $derived(editing && reason.trim() && (newValue === null
    ? editing.scope !== 'global' : Number.isSafeInteger(newValue) && newValue >= 0));
  let fallback = $derived(editing?.target
    ? report.policies.find(row => row.scope === editing.scope && !row.target)?.maximum : null);
  let effective = $derived(newValue ?? fallback);
  let occupied = $derived(editing?.reserved == null ? null : editing.reserved + editing.in_use + editing.reclaiming);

  function label(row) {
    if (row.target) return row.label ?? row.target;
    if (row.scope === 'zone') return t('Default per zone');
    if (row.scope === 'user') return t('Default per user');
    return t(row.scope === 'global' ? 'System-wide' : 'Scope default');
  }

  async function load() {
    if (busy) return;
    busy = true;
    error = '';
    try {
      report = await api(path);
      editing = null;
    } catch {
      error = t('Failed to load VKS quotas.');
    } finally {
      busy = false;
    }
  }

  async function edit(row, value = row.configured_maximum) {
    editing = row;
    maximum = value ?? '';
    reason = '';
    error = '';
    await tick();
    dialog.showModal();
  }

  async function save(event) {
    event.preventDefault();
    if (!valid || busy) return;
    busy = true;
    error = '';
    try {
      await api(path, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ revision: report.revision, scope: editing.scope,
          target: editing.target || null, maximum: newValue, reason: reason.trim() }),
      });
      dialog.close();
      editing = null;
      try { report = await api(path); }
      catch { error = t('Quota saved. Refresh to see the updated policy.'); }
    } catch (failure) {
      error = t(failure.message);
    } finally {
      busy = false;
    }
  }
  onMount(() => { void load(); });
</script>

{#snippet limitRow(row)}
  <div class="target">
    <div>
      <strong>{#if isLegacy(row)}{t(scopes[row.scope])} · {/if}{label(row)}</strong>
      {#if row.parent}<small>{row.parent}</small>{/if}
      {#if row.target}
        <small>{t('In use')} {row.in_use}
          {#if row.reserved} · {t('Reserved')} {row.reserved}{/if}
          {#if row.reclaiming} · {t('Reclaiming')} {row.reclaiming}{/if}
        </small>
      {/if}
    </div>
    <div>
      {#if row.maximum != null}
        {t('Maximum clusters')} <b>{row.maximum}</b>
        {#if row.configured_maximum == null}<small>{t('Scope default')}</small>{/if}
      {:else}
        {t('No separate limit')}
      {/if}
      {#if row.remaining != null}
        <small>{t('Quota remaining')} <b>{row.remaining}</b></small>
      {/if}
      {#if row.over_limit}<strong class="error">{t('Over limit')} {row.over_limit}</strong>{/if}
    </div>
    <button type="button" class="secondary" disabled={busy || (row.target && !row.label)}
      onclick={() => edit(row, isLegacy(row) ? null : row.configured_maximum)}>
      {t(isLegacy(row) ? 'Remove limit' : 'Edit')}
    </button>
  </div>
{/snippet}

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('VKS cluster quotas')}</h2>
    <button type="button" class="secondary" disabled={busy} onclick={load}>{t(report ? 'Refresh' : 'Load quotas')}</button>
  </div>
  {#if error && !editing}<p class="error report-text" role="alert">{error}</p>{/if}
  {#if globalQuota}
    <section class="report-text">
      <h3>{t(report.zone_accounting === 'control_plane' ? 'Control plane limits per zone' : 'Cluster limits per zone')}</h3>
      <p class="muted">{t(report.zone_accounting === 'control_plane'
        ? 'Each cluster counts in its control plane zone, including during reservation and reclamation.'
        : 'Each cluster counts once in every zone it uses. Reservations and pending releases count toward usage.')}</p>
      {#if zoneDefault}{@render limitRow(zoneDefault)}{/if}
      {#each zones as row (row.target)}
        {@render limitRow(row)}
      {:else}
        <p class="muted">{t('No zones registered.')}</p>
      {/each}
    </section>
    <section class="report-text">
      <h3>{t('Cluster limits per user')}</h3>
      <p class="muted">{t('Each user shares available capacity. Individual limits override the user default.')}</p>
      {#if userDefault}{@render limitRow(userDefault)}{/if}
      {#if users.length > 5 || search}
        <label>{t('Search targets')} <input type="search" bind:value={search} /></label>
      {/if}
      {#each visibleUsers as row (row.target)}
        {@render limitRow(row)}
      {:else}
        <p class="muted">{t('No matching quota targets.')}</p>
      {/each}
    </section>
    <div class="overview">
      <div>{t('System limit')}<strong>{globalQuota.maximum}</strong></div>
      <div>{t('In use')}<strong>{globalQuota.in_use}</strong></div>
      <div>{t('Quota remaining')}<strong>{globalQuota.remaining}</strong></div>
      <button type="button" disabled={busy} onclick={() => edit(globalQuota)}>{t('Edit limit')}</button>
    </div>
    {#if globalQuota.reserved || globalQuota.reclaiming || globalQuota.over_limit}
      <p class="report-text">
        {t('Reserved')} {globalQuota.reserved} · {t('Reclaiming')} {globalQuota.reclaiming}
        {#if globalQuota.over_limit}<strong class="error">{t('Over limit')} {globalQuota.over_limit}</strong>{/if}
      </p>
    {/if}
    {#if legacy.length}
      <details class="report-text" open={legacy.some(row => row.over_limit || row.remaining === 0)}>
        <summary>{t('Additional limits still enforced')} · {legacy.length}</summary>
        {#each legacy as row (row.scope + ':' + row.target)}{@render limitRow(row)}{/each}
      </details>
    {/if}
    {#if report.changes.length}
      <details class="report-text">
        <summary>{t('Quota change history')}</summary>
        <ul>
          {#each report.changes as change (change.revision)}
            {@const current = findPolicy(change)}
            {@const actor = users.find(user => user.target === change.actor_id)}
            <li>
              <strong>{t(scopes[change.scope])}{#if change.scope !== 'global'} · {current ? label(current) : change.target}{/if}</strong>
              · {change.old_maximum ?? t('Inherited')} → {change.new_maximum ?? t('Inherited')}
              <small>{new Date(change.changed_at).toLocaleString()} · {actor?.label ?? change.actor_id} · {change.reason}</small>
              {#if current && !isLegacy(current)}
                <button type="button" class="secondary" disabled={busy || (current.target && !current.label)}
                  onclick={() => edit(current, change.old_maximum)}>{t('Restore previous value')}</button>
              {/if}
            </li>
          {/each}
        </ul>
      </details>
    {/if}
  {/if}
</section>

<dialog bind:this={dialog} aria-labelledby="quota-title" oncancel={event => {
  if (busy) event.preventDefault();
  else { editing = null; error = ''; }
}}>
  {#if editing}
    <form onsubmit={save}>
      <h2 id="quota-title">{t(scopes[editing.scope])}{#if editing.scope !== 'global'} · {label(editing)}{/if}</h2>
      {#if editing.updated_at}<small class="muted">{t('Updated')} · {new Date(editing.updated_at).toLocaleString()}</small>{/if}
      {#if editing.parent}<small>{editing.parent}</small>{/if}
      {#if isLegacy(editing)}
        <strong>{t('Remove limit')}</strong>
      {:else}
        <label>{t('Maximum clusters')}
          <input type="number" min="0" step="1" required={editing.scope === 'global'} bind:value={maximum} />
        </label>
        {#if editing.scope !== 'global'}<small class="muted">{t('Leave blank to remove this limit. Other limits still apply.')}</small>{/if}
      {/if}
      <label>{t('Reason')} <input type="text" maxlength="512" required bind:value={reason} /></label>
      <p class="muted" aria-live="polite">
        {t('Maximum clusters')} · {editing.maximum ?? t('No separate limit')} → {effective ?? t('No separate limit')}
        {#if effective != null && occupied !== null}
          · {t('Quota remaining')} {Math.max(0, effective - occupied)}
          {#if occupied > effective}<strong class="error">{t('Over limit')} {occupied - effective}</strong>{/if}
        {/if}
      </p>
      {#if error}<p class="error" role="alert">{error}</p>{/if}
      <div class="dialog-actions">
        <button type="button" class="secondary" disabled={busy} onclick={() => { dialog.close(); editing = null; error = ''; }}>{t('Cancel')}</button>
        <button type="submit" disabled={!valid || busy}>{t('Save')}</button>
      </div>
    </form>
  {/if}
</dialog>

<style>
  .overview, .target { display: flex; flex-wrap: wrap; gap: .8rem; align-items: center; }
  .overview { border-top: 1px solid var(--line); padding: 1.2rem 1rem; color: var(--muted); }
  .overview div { flex: 1; }
  .overview strong { display: block; font-size: 1.5rem; color: var(--accent); }
  h3 { margin: 0; font-size: 1rem; }
  .report-text p { margin: .3rem 0 .85rem; }
  section.report-text { border-top: 1px solid var(--line); }
  small { display: block; color: var(--muted); }
  .target b { color: var(--accent); }
  summary { padding-block: .55rem; }
  label { display: grid; gap: .35rem; min-width: 0; }
  input { width: 100%; min-width: 0; }
  .report-text label { margin-block: .8rem; }
  .target, details { border-top: 1px solid var(--line); }
  .target { padding-block: .8rem; }
  .target > div:first-child { flex: 1 1 10rem; }
  .report-text { padding: .9rem 1rem; margin: 0; overflow-wrap: anywhere; }
  summary { cursor: pointer; font-weight: 600; }
  li { margin-block: .45rem; }
  dialog { overflow-wrap: anywhere; }
  @media (max-width: 560px) {
    .overview button { width: 100%; }
    .target > div:first-child { flex-basis: 100%; }
    .target button { margin-left: auto; }
  }
</style>
