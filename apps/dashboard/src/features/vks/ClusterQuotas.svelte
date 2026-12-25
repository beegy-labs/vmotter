<script>
  import { onMount, tick } from 'svelte';
  let { api, t } = $props();
  const path = '/api/settings/vks/quotas';
  const scopes = { global: 'System-wide', user: 'User', project: 'Project', region: 'Region', vpc: 'VPC', zone: 'Zone' };
  let report = $state(null);
  let busy = $state(false);
  let error = $state('');
  let dialog;
  let globalQuota = $derived(report?.policies.find(row => row.scope === 'global'));
  let scope = $state('project');
  let search = $state('');
  let editing = $state(null);
  let maximum = $state('');
  let reason = $state('');
  let visible = $derived((report?.policies ?? []).filter(row =>
    row.scope !== 'global' && (!scope || row.scope === scope) && (!search.trim() ||
      [row.label, row.target, row.parent].some(value => value?.toLowerCase().includes(search.trim().toLowerCase())))
  ));
  let newValue = $derived(maximum === '' || maximum === undefined ? null : Number(maximum));
  let valid = $derived(editing && reason.trim() && (newValue === null
    ? editing.scope !== 'global' : Number.isSafeInteger(newValue) && newValue >= 0));
  let fallback = $derived(editing?.target
    ? report.policies.find(row => row.scope === editing.scope && !row.target)?.maximum : null);
  let effective = $derived(newValue ?? fallback);
  let occupied = $derived(editing?.reserved == null ? null : editing.reserved + editing.in_use + editing.reclaiming);

  function label(row) {
    return row.target ? row.label ?? row.target : t(row.scope === 'global' ? 'System-wide' : 'Scope default');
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

  function restore(change) {
    const current = report.policies.find(row => row.scope === change.scope && row.target === change.target);
    if (current) edit(current, change.old_maximum);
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

<section class="panel" aria-busy={busy}>
  <div class="panel-heading">
    <h2>{t('VKS cluster quotas')}</h2>
    <button type="button" class="secondary" disabled={busy} onclick={load}>{t(report ? 'Refresh' : 'Load quotas')}</button>
  </div>
  {#if error && !editing}<p class="error report-text" role="alert">{error}</p>{/if}
  {#if globalQuota}
    <div class="overview">
      <div>{t('System limit')}<strong>{globalQuota.maximum}</strong></div>
      <div>{t('In use')}<strong>{globalQuota.in_use}</strong></div>
      <div>{t('Remaining')}<strong>{globalQuota.remaining}</strong></div>
      <button type="button" disabled={busy} onclick={() => edit(globalQuota)}>{t('Edit limit')}</button>
    </div>
    {#if globalQuota.reserved || globalQuota.reclaiming || globalQuota.over_limit}
      <p class="report-text">
        {t('Reserved')} {globalQuota.reserved} · {t('Reclaiming')} {globalQuota.reclaiming}
        {#if globalQuota.over_limit}<strong class="error">{t('Over limit')} {globalQuota.over_limit}</strong>{/if}
      </p>
    {/if}
    <details class="report-text">
      <summary>{t('Limits by scope')}</summary>
      <div class="controls">
        <label>{t('Scope')}
          <select bind:value={scope} onchange={() => { search = ''; }}>
            <option value="">{t('All')}</option>
            {#each Object.entries(scopes) as [id, name] (id)}
              {#if id !== 'global'}<option value={id}>{t(name)}</option>{/if}
            {/each}
          </select>
        </label>
        <label>{t('Search targets')} <input type="search" bind:value={search} /></label>
      </div>
      {#each visible as row (row.scope + ':' + row.target)}
        <div class="target">
          <div>
            <strong>{#if !scope}{t(scopes[row.scope])} · {/if}{label(row)}</strong>
            {#if row.parent}<div class="muted">{row.parent}</div>{/if}
            {#if row.target}
              <div class="muted">
                {t('In use')} {row.in_use}
                {#if row.reserved} · {t('Reserved')} {row.reserved}{/if}
                {#if row.reclaiming} · {t('Reclaiming')} {row.reclaiming}{/if}
                {#if row.remaining != null} · {t('Remaining')} {row.remaining}{/if}
              </div>
            {/if}
          </div>
          <div>
            {#if row.maximum == null}{t('No separate limit')}
            {:else}
              {t('Maximum clusters')} {row.maximum}
              {#if row.configured_maximum == null}<div class="muted">{t('Inherited')}</div>{/if}
              {#if row.over_limit}<div class="error">{t('Over limit')} {row.over_limit}</div>{/if}
            {/if}
          </div>
          <button type="button" class="secondary" disabled={busy || (row.target && !row.label)}
            onclick={() => edit(row)}>{t('Edit')}</button>
        </div>
      {:else}
        <p class="empty">{t('No matching quota targets.')}</p>
      {/each}
    </details>
    {#if report.changes.length}
      <details class="report-text">
        <summary>{t('Quota change history')}</summary>
        <ul>
          {#each report.changes as change (change.revision)}
            <li>
              {new Date(change.changed_at).toLocaleString()} · {t(scopes[change.scope])}
              {#if change.scope !== 'global'} · {change.target || t('Scope default')}{/if}
              · {change.old_maximum ?? t('Inherited')} → {change.new_maximum ?? t('Inherited')}
              · {change.actor_id} · {change.reason}
              <button type="button" class="secondary" disabled={busy} onclick={() => restore(change)}>{t('Restore previous value')}</button>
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
      <label>{t('Maximum clusters')}
        <input type="number" min="0" step="1" required={editing.scope === 'global'} bind:value={maximum} />
      </label>
      {#if editing.scope !== 'global'}<small class="muted">{t('Leave blank to remove this limit. Other limits still apply.')}</small>{/if}
      <label>{t('Reason')} <input type="text" maxlength="512" required bind:value={reason} /></label>
      <p class="muted" aria-live="polite">
        {t('Maximum clusters')} · {editing.maximum ?? t('No separate limit')} → {effective ?? t('No separate limit')}
        {#if effective != null && occupied !== null}
          · {t('Remaining')} {Math.max(0, effective - occupied)}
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
  .overview, .controls, .target { display: flex; flex-wrap: wrap; gap: .8rem; align-items: center; }
  .overview { padding: 1.2rem 1rem; color: var(--muted); }
  .overview div { flex: 1; }
  .overview strong { display: block; font-size: 1.5rem; color: var(--accent); }
  .controls { padding-block: 1rem; align-items: end; }
  label { display: grid; gap: .35rem; min-width: 0; }
  input, select { width: 100%; min-width: 0; }
  .controls label:last-child { flex: 1 1 12rem; }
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
