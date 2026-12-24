<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { onMount, untrack } from 'svelte';
  import { roleCount } from '../../shared/observability/observation.js';
  import { pageTitles } from '../../app/admin-navigation.js';
  import InstallationPaths from './InstallationPaths.svelte';
  import { installationRole } from '../../shared/observability/installation-roles.js';
  import { observationLabels, observationOptions, observationRefreshMs } from '../../shared/observability/observation.js';

  let { api, t, section, open, openNode } = $props();
  const paths = untrack(() => section === 'communication-paths');
  const order = ['edge', 'controller', 'compute'];
  const scopeFields = ['region', 'zone', 'site', 'role', 'state', 'offset', 'tab'];
  const tabs = { management: 'Management traffic', ingress: 'Inbound traffic', egress: 'Outbound traffic', internal: 'Internal traffic' };
  const labels = { ...observationLabels, unverified: 'Unverified' };
  let filters = $state(urlFilters());
  let search = $state('');
  let data = $state(null);
  let selected = $state(null);
  let error = $state('');
  let busy = $state(false);
  let fallback = $state(false);
  let opener;
  const descriptions = { controller: 'Control server', edge: 'Gateway role', compute: 'Compute host' };
  let request;
  let debounce;
  let dialog = $state();
  let pathList = $state();
  let detail = $derived(data?.rows.find(row => row.server_id === selected?.server_id && row.role === selected?.role));

  function urlFilters() {
    const query = new URLSearchParams(location.search);
    const validId = /^(unassigned|[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12})$/i;
    const ids = ['region', 'zone', 'site'];
    const result = Object.fromEntries(ids.map(key => [key, validId.test(query.get(key) ?? '') ? query.get(key) : '']));
    const offset = Number(query.get('offset'));
    return {
      ...result,
      role: order.includes(query.get('role')) ? query.get('role') : '',
      state: Object.hasOwn(labels, query.get('state')) ? query.get('state') : '',
      offset: Number.isSafeInteger(offset) && offset > 0 ? offset : 0,
      tab: Object.hasOwn(tabs, query.get('tab')) ? query.get('tab') : 'management'
    };
  }

  function syncUrl() {
    const url = new URL(location.href);
    url.searchParams.set('area', 'monitor');
    url.searchParams.set('view', paths ? 'paths' : 'topology');
    for (const key of scopeFields) {
      if (filters[key] && (key !== 'tab' || paths)) url.searchParams.set(key, filters[key]);
      else url.searchParams.delete(key);
    }
    if (url.href !== location.href) history.pushState(history.state, '', url);
  }

  function resetDetail() {
    selected = null;
    if (dialog?.open) dialog.close();
  }

  function change(changes, keepOffset = false) {
    const locationChanged = ['region', 'zone', 'site'].some(key => key in changes && changes[key] !== filters[key]);
    filters = { ...filters, ...changes, offset: keepOffset ? changes.offset : 0 };
    if (data && !locationChanged) data = { ...data, rows: [], total: null, next_offset: null, previous_offset: null };
    if (locationChanged && data) data = { ...data, rows: [], total: null, as_of: null, previous_offset: null, next_offset: null,
      roles: data.roles.map(role => ({ ...role, verified: null, registered: null, unknown: null, responding: null, states: {} })),
      server_count: null, unmapped_compute_count: null };
    syncUrl();
    resetDetail();
    void refresh(true);
  }

  async function refresh(replace = false) {
    if (request && !replace) return;
    request?.abort();
    const active = new AbortController();
    request = active;
    busy = true;
    const query = new URLSearchParams();
    for (const key of scopeFields) {
      if (key !== 'tab' && filters[key]) query.set(key, filters[key]);
    }
    if (search.trim()) query.set('q', search.trim());
    try {
      const result = await api('/api/monitor/installation?' + query, observationOptions(active.signal));
      if (active.signal.aborted) return;
      data = result;
      fallback = false;
      error = '';
      if (selected && !result.rows.some(row => row.server_id === selected.server_id && row.role === selected.role)) resetDetail();
    } catch (failure) {
      if (active.signal.aborted) return;
      fallback = failure.status === 404;
      if (fallback) data = null;
      error = failure.message;
    } finally {
      if (request === active) {
        request = null;
        busy = false;
      }
    }
  }

  function locations(level) {
    const parent = { zone: 'region', site: 'zone' }[level];
    const found = new Map();
    for (const row of data?.locations ?? []) {
      if (filters.region && level === 'site' && (row.region_id ?? 'unassigned') !== filters.region) continue;
      if (parent && filters[parent] && (row[parent + '_id'] ?? 'unassigned') !== filters[parent]) continue;
      found.set(row[level + '_id'] ?? 'unassigned', row[level] ?? t('Unassigned'));
    }
    return [...found.entries()].sort((a, b) => a[1].localeCompare(b[1]));
  }

  const time = value => value == null ? '—' : new Date(value * 1000).toLocaleString();
  const locationName = row => ['region', 'zone', 'site'].map(level =>
    data.locations.find(location => location[level + '_id'] === row[level + '_id'])?.[level]).filter(Boolean).join(' / ') || t('Unassigned');

  onMount(() => {
    void refresh();
    const timer = setInterval(refresh, observationRefreshMs);
    const restore = () => {
      filters = urlFilters();
      data = null;
      resetDetail();
      void refresh(true);
    };
    window.addEventListener('popstate', restore);
    return () => {
      window.removeEventListener('popstate', restore);
      clearInterval(timer);
      clearTimeout(debounce);
      request?.abort();
    };
  });
</script>

{#if fallback}
  <p role="status">{t('Update the Master to view installation status.')}</p>
{/if}
  <PageHeader>
    <div><h1>{t(pageTitles[section])}</h1>
      {#if data?.as_of}<small class="muted">{t('Last refreshed')} · {time(data.as_of)}</small>{/if}
    </div>
    <div class="action-list">
      {#if paths}<button type="button" class="secondary" onclick={() => open('edge-history')}>{t('Edge traffic')}</button>{/if}
      <button type="button" class="secondary" onclick={() => { void refresh(true); void pathList?.refresh(); }} disabled={busy}>{t('Refresh')}</button>
    </div>
  </PageHeader>

  {#if error && !fallback}<p class="error" role="alert">{t(error)}</p>{/if}
  {#if data}
    <section class="panel install-panel" aria-label={t('Installation topology')}>
      <div class="install-toolbar">
        {#if !paths}<strong>{t('Physical servers')} · {data.server_count ?? '—'}</strong>
        <span>{t('Registered roles')} · {data.roles.every(item => Number.isInteger(item.registered))
          ? data.roles.reduce((total, item) => total + item.registered, 0) : '—'}</span>{/if}
        {#each [['region','Region'], ['zone','Zone'], ['site','Site']] as [key, label] (key)}
          {@const options = locations(key)}
          {#if options.length > 1 || filters[key]}
            <label>{t(label)}
              <select value={filters[key]} onchange={event => {
                const changes = { [key]: event.currentTarget.value };
                if (key === 'region') changes.zone = '';
                if (key !== 'site') changes.site = '';
                change(changes);
              }}>
                <option value="">{t('All')}</option>
                {#each options as [id, name] (id)}<option value={id}>{name}</option>{/each}
              </select>
            </label>
          {:else if options.length}
            <small>{t(label)} · {options[0][1]}</small>
          {/if}
        {/each}
        {#if paths}
          <label>{t('Role')}
            <select value={filters.role} onchange={event => change({ role: event.currentTarget.value })}>
              <option value="">{t('All')}</option>
              {#each order as role (role)}<option value={role}>{installationRole(role, t)}</option>{/each}
            </select>
          </label>
        {/if}
      </div>
      {#if !paths}
        {#if data.unmapped_compute_count}
          <p role="status">{t('Nodes missing physical server registration: {count}', { count: data.unmapped_compute_count })}</p>
        {/if}
        <div class="install-toolbar">
          <strong>{t('Responding / registered')}</strong>
          {#each ['failed', 'stale'] as state}
            {@const count = roleCount(data.roles, state)}
            {#if count > 0 || filters.state === state}
              <button type="button" class="secondary" class:failure={state === 'failed'}
                class:delay={state === 'stale'} aria-pressed={filters.state === state}
                onclick={() => { search = ''; change({ role: '', state: filters.state === state ? '' : state }); }}>
                {t(labels[state])} · {count ?? '—'}
              </button>
            {:else}
              <small>{t(labels[state])} · {count ?? '—'}</small>
            {/if}
          {/each}
        </div>
        <div class="install-topology" role="group" aria-label={t('Responding / registered')}>
          {#each order as role (role)}
            {@const summary = data.roles.find(item => item.role === role)}
            <button type="button" class="secondary install-role" aria-pressed={filters.role === role}
              onclick={() => change({ role: filters.role === role ? '' : role })}>
              <strong>{installationRole(role, t)} · {t(descriptions[role])}</strong>
              <b class="role-count">{summary?.responding ?? '—'} / {summary?.registered ?? '—'}</b>
              <small>{t('Installation verified')} · {summary?.verified ?? '—'}</small>
              {#if summary?.unknown}<small>{t('Unverified')} {summary.unknown}</small>{/if}
              {#if summary?.states.stale}<small class="delay">{t('Collection delayed')} {summary.states.stale}</small>{/if}
              {#if summary?.states.failed}<small class="failure">{t('Collection failed')} {summary.states.failed}</small>{/if}
            </button>
          {/each}
        </div>
      {:else}
        <div class="path-types" role="group" aria-label={t('Communication paths')}>
          {#each Object.entries(tabs) as [kind, label] (kind)}
            <button type="button" aria-pressed={filters.tab === kind}
              onclick={() => { filters.tab = kind; syncUrl(); }}>{t(label)}</button>
          {/each}
        </div>
        {#if filters.tab === 'management'}
          <p class="muted direction">
            <span>Edge → Master · {t('Policy retrieval and status reports')}</span>
            <span>Master → Node · {t('SSH commands and observations')}</span>
          </p>
        {/if}
        {#if filters.tab}
          {#key JSON.stringify([filters.tab, filters.region, filters.zone, filters.site, filters.role])}
            <InstallationPaths bind:this={pathList} {api} {t} kind={filters.tab} scope={filters} />
          {/key}
        {/if}
      {/if}
    </section>
  {/if}
  {#if data && !paths}
    <section class="panel install-panel">
      <h2>{t('Registered roles')} · {data.total ?? '—'}</h2>
      <div class="install-toolbar">
        <label>{t('Search physical servers')}
          <input type="search" maxlength="100" bind:value={search} oninput={() => {
            clearTimeout(debounce);
            debounce = setTimeout(() => change({}), 250);
          }} />
        </label>
        <label>{t('Status')}
          <select value={filters.state} onchange={event => change({ state: event.currentTarget.value })}>
            <option value="">{t('All')}</option>
            {#each Object.entries(labels) as [state, label] (state)}<option value={state}>{t(label)}</option>{/each}
          </select>
        </label>
      </div>
      <div class="table-scroll">
        <table class="admin-table">
          <thead><tr>
            {#each ['Physical server', 'Role', 'Location', 'Status', 'Last successful observation'] as heading (heading)}
              <th scope="col">{t(heading)}</th>
            {/each}
          </tr></thead>
          <tbody>
            {#each data.rows as row (row.server_id + '/' + row.role)}
              <tr>
                <th scope="row"><button type="button" class="text-button" onclick={event => { opener = event.currentTarget; selected = row; dialog.showModal(); }}>{row.name}</button></th>
                <td data-label={t('Role')}>{installationRole(row.role, t)}</td><td data-label={t('Location')}>{locationName(row)}</td>
                <td data-label={t('Status')}>{t(labels[row.state])}</td><td data-label={t('Last successful observation')}>{time(row.last_success_at)}</td>
              </tr>
            {:else}
              <tr><td colspan="5">{t('No matching resources')}</td></tr>
            {/each}
          </tbody>
        </table>
      </div>
      {#if data.previous_offset != null || data.next_offset != null}
        <div class="install-toolbar pagination">
          <button class="secondary" type="button" disabled={data.previous_offset == null || busy}
            onclick={() => change({ offset: data.previous_offset }, true)}>{t('Previous')}</button>
          <button class="secondary" type="button" disabled={data.next_offset == null || busy}
            onclick={() => change({ offset: data.next_offset }, true)}>{t('Next')}</button>
        </div>
      {/if}
    </section>

  {:else if !data && !error && !fallback}
    <p role="status">{t('Loading…')}</p>
  {/if}

<dialog bind:this={dialog} onclose={() => { selected = null; opener?.focus(); }} aria-labelledby="installation-device">
  {#if detail}
    <div class="install-toolbar"><h2 id="installation-device">{detail.name} · {installationRole(detail.role, t)}</h2>
      <button type="button" class="secondary" onclick={resetDetail}>{t('Close')}</button>
    </div>
    <dl>
      <dt>{t('Location')}</dt><dd>{locationName(detail)}</dd>
      <dt>{t('Installation source')}</dt><dd>{t('Registered physical inventory')}</dd>
      <dt>{t('Version')}</dt><dd>{detail.version ?? '—'}</dd>
      <dt>{t('Installation verified')}</dt><dd>{time(detail.verified_at)}</dd>
      <dt>{t('Status')}</dt><dd>{t(labels[detail.state])}</dd>
      <dt>{t('Last successful observation')}</dt><dd>{time(detail.last_success_at)}</dd>
      {#if detail.last_failure_at}<dt>{t('Last failed observation')}</dt><dd>{time(detail.last_failure_at)}</dd>{/if}
      {#if detail.reason === 'not_configured'}<dt>{t('Reason')}</dt><dd>{t('Node is missing from the Master configuration.')}</dd>{/if}
      {#if detail.policy_state}<dt>{t('Edge policy')}</dt><dd>{t(({ applied: 'Applied', failed: 'Policy application failed', pending: 'Pending' })[detail.policy_state])}</dd>{/if}
    </dl>
    <InstallationPaths {api} {t} kind="management" scope={filters} serverId={detail.server_id} />
    {#if detail.worker_id}<button type="button" class="secondary" onclick={() => openNode(detail.worker_id, detail.region_id)}>{t('View Node')}</button>{/if}
  {/if}
</dialog>

<style>
  .install-panel{container-type:inline-size;padding:1rem;margin-bottom:1rem}
  .install-toolbar{display:flex;align-items:center;flex-wrap:wrap;gap:.75rem;margin-block:.5rem}
  .install-toolbar label{display:grid;gap:.2rem;min-width:0}
  .install-topology { display:grid; grid-template-columns:repeat(3,minmax(0,1fr)); gap:.75rem; }
  .install-role { display:grid; align-content:start; gap:.25rem; padding:.875rem 1rem; text-align:start; word-break:keep-all; white-space:normal; overflow-wrap:anywhere; }
  .role-count { font-size:1.375rem; }
  .install-panel .failure { color:#a52626; }
  .install-panel .delay { color:#904600; }
  .install-panel [aria-pressed=true] { border-color:var(--accent); color:var(--accent); background:#edf7f3; }
  .path-types,.direction { display:flex; gap:.5rem 1rem; flex-wrap:wrap; }
  .path-types { border-bottom:1px solid var(--line); }
  .path-types button { border:0; border-radius:0; border-bottom:3px solid transparent; padding:.5rem .25rem; white-space:normal; }
  .path-types button[aria-pressed=true] { background:white; font-weight:700; }
  .direction { margin:.75rem 0; }
  @container (max-width: 36rem) {
    .install-topology { grid-template-columns:1fr; gap:.5rem; }
    .install-role { grid-template-columns:1fr auto; padding:.625rem .75rem; }
    .role-count { grid-column:2; grid-row:1/3; align-self:center; }
    .path-types { display:grid; grid-template-columns:repeat(2,minmax(0,1fr)); gap:.25rem; }
  }
  .pagination{justify-content:flex-end}
  dt{font-weight:600}dd{margin:0 0 .4rem}
  dialog{width:min(42rem,calc(100vw - 2rem));max-height:85vh;overflow:auto}
</style>
