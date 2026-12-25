<script>
  import { onMount } from 'svelte';
  let { api, t } = $props();
  const path = '/api/settings/vks/quotas';
  const scopes = { global: 'Installation', user: 'User', project: 'Project', region: 'Region', vpc: 'VPC', zone: 'Zone' };
  let report = $state(null);
  let busy = $state(false);
  let error = $state('');
  let scope = $state('');
  let search = $state('');
  let editing = $state(null);
  let maximum = $state('');
  let reason = $state('');
  let visible = $derived((report?.policies ?? []).filter(row =>
    (!scope || row.scope === scope) && (!search.trim() ||
      [row.label, row.target, row.parent].some(value => value?.toLowerCase().includes(search.trim().toLowerCase())))
  ));
  let newValue = $derived(maximum === '' || maximum === undefined ? null : Number(maximum));
  let valid = $derived(editing && reason.trim() && (newValue === null
    ? editing.scope !== 'global' : Number.isSafeInteger(newValue) && newValue >= 0));
  let occupied = $derived(editing?.reserved == null ? null : editing.reserved + editing.in_use + editing.reclaiming);

  function label(row) {
    return row.target ? row.label ?? row.target : t(row.scope === 'global' ? 'Installation' : 'Scope default');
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

  function edit(row, value = row.configured_maximum) {
    editing = row;
    maximum = value ?? '';
    reason = '';
    error = '';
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
  {#if error}<p class="error report-text" role="alert">{error}</p>{/if}
  {#if report}
    <div class="controls">
      <label>{t('Scope')}
        <select bind:value={scope}>
          <option value="">{t('All')}</option>
          {#each Object.entries(scopes) as [id, name] (id)}<option value={id}>{t(name)}</option>{/each}
        </select>
      </label>
      <label>{t('Search targets')} <input type="search" bind:value={search} /></label>
    </div>
    {#if editing}
      <form class="controls" onsubmit={save}>
        <strong>{t(scopes[editing.scope])} · {label(editing)}</strong>
        <label>{t('Maximum clusters')}
          <input type="number" min="0" step="1" required={editing.scope === 'global'} bind:value={maximum} />
        </label>
        <label>{t('Reason')} <input type="text" maxlength="512" required bind:value={reason} /></label>
        <button type="submit" disabled={!valid || busy}>{t('Save')}</button>
        <button type="button" class="secondary" disabled={busy} onclick={() => { editing = null; }}>{t('Cancel')}</button>
        <p class="preview muted" aria-live="polite">
          {t('Maximum clusters')} · {editing.configured_maximum ?? t('Inherited')} → {newValue ?? t('Inherited')}
          {#if newValue !== null && occupied !== null}
            · {t('Remaining')} {Math.max(0, newValue - occupied)}
            · {t('Over limit')} {Math.max(0, occupied - newValue)}
          {/if}
        </p>
      </form>
    {/if}
    <div class="table-scroll">
      <table>
        <thead><tr>
          <th scope="col">{t('Scope')}</th><th scope="col">{t('Target')}</th>
          <th scope="col">{t('Maximum clusters')}</th><th scope="col">{t('In use')}</th>
          <th scope="col">{t('Reserved')}</th><th scope="col">{t('Reclaiming')}</th>
          <th scope="col">{t('Remaining')}</th><th scope="col">{t('Over limit')}</th>
          <th scope="col">{t('Updated')}</th><th scope="col">{t('Actions')}</th>
        </tr></thead>
        <tbody>
          {#each visible as row (row.scope + ':' + row.target)}
            <tr>
              <td>{t(scopes[row.scope])}</td>
              <td>{label(row)}{#if row.parent}<div class="muted">{row.parent}</div>{/if}</td>
              <td>{row.maximum ?? '—'}{#if row.maximum != null && row.configured_maximum == null}<div class="muted">{t('Inherited')}</div>{/if}</td>
              <td>{row.in_use ?? '—'}</td><td>{row.reserved ?? '—'}</td><td>{row.reclaiming ?? '—'}</td>
              <td>{row.remaining ?? '—'}</td><td>{row.over_limit ?? '—'}</td>
              <td>{row.updated_at ? new Date(row.updated_at).toLocaleString() : '—'}</td>
              <td><button type="button" class="secondary" disabled={busy || (row.target && !row.label)}
                onclick={() => edit(row)}>{t('Edit')}</button></td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
    {#if visible.length === 0}<p class="empty">{t('No matching quota targets.')}</p>{/if}
    {#if report.changes.length}
      <details class="report-text">
        <summary>{t('Quota change history')}</summary>
        <ul>
          {#each report.changes as change (change.revision)}
            <li>
              {new Date(change.changed_at).toLocaleString()} · {t(scopes[change.scope])}
              · {change.target || t('Scope default')}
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

<style>
  .controls { display: flex; flex-wrap: wrap; align-items: end; gap: .7rem; padding: 1rem; }
  .controls label { display: grid; gap: .35rem; }
  .controls input[type="number"] { max-width: 11rem; }
  .preview { flex-basis: 100%; margin: 0; }
  .report-text { padding: .75rem 1rem; overflow-wrap: anywhere; }
  li { margin-block: .45rem; }
</style>
