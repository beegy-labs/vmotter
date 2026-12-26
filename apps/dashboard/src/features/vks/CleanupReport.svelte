<script>
  import { onMount } from 'svelte';
  import OwnerSelect from '../identity/OwnerSelect.svelte';
  import { loadOwners, ownerName } from '../identity/resource-owners.js';
  let owners = $state([]);
  let { api, t } = $props();
  let project = $state('');
  let activeProject = $state('');
  let report = $state(null);
  let pages = $state([null]);
  let busy = $state(false);
  let error = $state(false);

  const states = {
    deletion_failed: 'Deletion failed',
    provisioning_failed: 'Provisioning failed',
    port_still_reserved: 'Port still reserved',
    deletion_recorded: 'Deletion recorded',
    active_rollout: 'Node update in progress',
    deletion_in_progress: 'Deletion in progress',
    retirement_recorded: 'Retirement recorded',
    retirement_not_requested: 'Retirement not requested',
    provisioning_in_progress: 'Provisioning in progress',
    retirement_blocked: 'Retirement blocked',
    group_delete_failed: 'Related node deletion failed',
    project_delete_pending: 'Waiting for another deletion in this account',
    missing_vm_identity: 'VM identity missing',
    no_job_record: 'No job record',
    awaiting_retirement: 'Waiting for retirement',
  };

  const nextActions = {
    verify_target_resources: 'Verify VM, Node and storage',
    review_rollout: 'Review node update',
    review_project_deletions: 'Review other deletions',
    review_retirement_scope: 'Review retirement scope',
    verify_resource_absence: 'Verify resource removal',
    wait_for_reconciler: 'Waiting for the next cleanup check',
  };

  async function load(nextPages, filter) {
    if (busy) return;
    error = false;
    busy = true;
    try {
      const params = new URLSearchParams();
      if (filter) params.set('project', filter);
      const after = nextPages.at(-1);
      if (after) params.set('after', after);
      [report, owners] = await Promise.all([api('/api/settings/vks/cleanup-report?' + params), loadOwners(api)]);
      pages = nextPages;
      activeProject = filter;
    } catch {
      error = true;
    } finally {
      busy = false;
    }
  }
  onMount(() => { void load([null], ""); });
</script>

<section class="panel" aria-busy={busy}>
  <div class="panel-heading"><h2>{t('VKS cleanup report')}</h2></div>
  <form onsubmit={event => { event.preventDefault(); load([null], project.trim()); }}>
    <OwnerSelect {owners} {t} bind:value={project} all disabled={busy} />
    <button type="submit" class="secondary" disabled={busy}>{t('Load report')}</button>
  </form>
  {#if error}<p class="error" role="alert">{t('Failed to load the cleanup report.')}</p>{/if}
  {#if report}
    <p class="muted">{t('Shared VKS')} · {t('Master records only. Verify VM, Node and storage before cleanup.')} ·
      <time datetime={report.checked_at}>{new Date(report.checked_at).toLocaleString()}</time>
    </p>
    {#if report.items.length}
      <div class="table-wrap">
        <table>
          <thead><tr>
            <th scope="col">{t('Resource owner')}</th><th scope="col">{t('Node')}</th>
            <th scope="col">{t('Status')}</th>
            <th scope="col">{t('Resources')}</th>
          </tr></thead>
          <tbody>
            {#each report.items as row (row.job_id ?? row.group_id)}
              <tr>
                <td>{ownerName(owners, row.project, t)}</td><td><code>{row.node_name ?? row.node_uid ?? '—'}</code></td>
                <td>
                  {t(states[row.state] ?? 'Unknown')}
                  {#if nextActions[row.next_action]}<div class="muted">{t(nextActions[row.next_action])}</div>{/if}
                  {#if row.retirement_checked_at}
                    <small class="muted">{t('Last checked')} · <time datetime={row.retirement_checked_at}>{new Date(row.retirement_checked_at).toLocaleString()}</time></small>
                  {/if}
                </td>
                <td>
                  <details>
                    <summary>{t('Details')}</summary>
                    <dl>
                      <dt>{t('Job')}</dt><dd>{row.job_id ?? '—'}</dd>
                      <dt>{t('VM')}</dt><dd>{row.vm_id ?? '—'}</dd>
                      <dt>{t('Node UID')}</dt><dd>{row.node_uid ?? '—'}</dd>
                      <dt>{t('Private IP')}</dt><dd>{row.address ?? '—'}</dd>
                      <dt>{t('Port ID')}</dt><dd>{row.port_id ?? '—'}</dd>
                      <dt>{t('Host')}</dt><dd>{row.host ?? '—'}</dd>
                    </dl>
                  </details>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else}
      <p class="empty">{t('No matching nodes.')}</p>
    {/if}
    {#if pages.length > 1 || report.next}
      <div class="report-nav">
        <button type="button" class="secondary" disabled={busy || pages.length === 1}
          onclick={() => load(pages.slice(0, -1), activeProject)}>{t('Previous')}</button>
        <button type="button" class="secondary" disabled={busy || !report.next}
          onclick={() => load([...pages, report.next], activeProject)}>{t('Next')}</button>
      </div>
    {/if}
  {/if}
</section>

<style>
  code { overflow-wrap: anywhere; }
  form, .report-nav { display: flex; gap: .75rem; align-items: end; flex-wrap: wrap; padding: 1rem; }
  form :global(label) { display: grid; gap: .35rem; }
  .report-nav { justify-content: flex-end; }
  .table-wrap { overflow-x: auto; }
  p { margin: 0; padding: .75rem 1rem; }
  dd { margin: 0 0 .3rem; overflow-wrap: anywhere; }
</style>
