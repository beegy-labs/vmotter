<script>
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  import { pageTitles } from '../../app/admin-navigation.js';
  import { onMount, tick } from 'svelte';

  let { api, images, t, limits } = $props();
  let templates = $state(null);
  let workerReleases = $state(null);
  let workerCluster = $state(null);
  let draft = $state(null);
  let nameInput = $state(null);
  let busy = $state(false);
  let error = $state('');
  let notice = $state('');

  async function load() {
    try {
      templates = await api('/api/settings/templates');
    } catch (failure) {
      error = failure.message;
    }
  }

  onMount(() => {
    void load();
    Promise.all([api('/api/settings/worker-releases'), api('/api/worker-cluster')])
      .then(([catalog, cluster]) => {
        workerReleases = Object.entries(catalog);
        workerCluster = cluster;
      })
      .catch((failure) => { error = failure.message; });
  });

  async function edit(template) {
    error = '';
    notice = '';
    draft = template
      ? { ...template, memory: template.memory_mib / 1024 }
      : { name: '', image: images[0] ?? '', vcpus: 2, memory: 4, root_disk_gib: 24, data_disk_gib: 100, enabled: true };
    await tick();
    nameInput?.focus();
  }

  function closeDraft() {
    draft = null;
    error = '';
  }

  async function save(event) {
    event.preventDefault();
    if (busy || !draft) return;
    busy = true;
    error = '';
    notice = '';
    try {
      await api(draft.id ? `/api/settings/templates/${draft.id}` : '/api/settings/templates', {
        method: draft.id ? 'PUT' : 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          name: draft.name.trim(), image: draft.image, vcpus: draft.vcpus,
          memory_mib: draft.memory * 1024,
          root_disk_gib: draft.root_disk_gib, data_disk_gib: draft.data_disk_gib, enabled: draft.enabled
        })
      });
      draft = null;
      notice = 'Template saved.';
      await load();
    } catch (failure) {
      error = failure.message;
    } finally {
      busy = false;
    }
  }
</script>

<PageHeader>
  <div>
    <h1>{t(draft ? (draft.id ? 'Edit template' : 'New template') : pageTitles['templates'])}</h1>
    {#if !draft}<p class="muted">{t('Set the images and sizes available when launching an instance.')}</p>{/if}
  </div>
  {#if draft}
    <button type="button" class="secondary" disabled={busy} onclick={closeDraft}>{t('Back to templates')}</button>
  {:else}
    <button type="button" class="primary" disabled={busy || !images.length} onclick={() => edit()}>{t('New template')}</button>
  {/if}
</PageHeader>

{#if error}<p class="error" role="alert">{t(error)}</p>{/if}
{#if notice}<p class="notice" role="status">{t(notice)}</p>{/if}
{#if draft}
  <section class="panel">
    <form class="create-form" onsubmit={save}>
      <div class="form-grid">
        <label>{t('Template name')}<input bind:this={nameInput} bind:value={draft.name} required maxlength="48" disabled={busy} /></label>
        <label>{t('Image')}
          <select bind:value={draft.image} required disabled={busy}>
            {#if draft.image && !images.includes(draft.image)}<option value={draft.image}>{draft.image} · {t('Unavailable')}</option>{/if}
            {#each images as image (image)}<option value={image}>{image}</option>{/each}
          </select>
        </label>
        <label>vCPU<input type="number" min="1" max={limits?.max_vcpus ?? 2147483647} step="1" bind:value={draft.vcpus} required disabled={busy} /></label>
        <label>{t('Memory (GiB)')}<input type="number" min={limits?.min_memory_gib ?? 1} max={limits?.max_memory_gib ?? 2097151} step="1" bind:value={draft.memory} required disabled={busy} /></label>
        <label>{t('Root disk (GiB)')}<input type="number" min={limits?.min_root_disk_gib ?? 24} max={limits?.max_disk_gib ?? 65536} step="1" bind:value={draft.root_disk_gib} required disabled={busy} /></label>
        <label>{t('Data disk (GiB)')}<input type="number" min={limits?.min_data_disk_gib ?? 1} max={limits?.max_disk_gib ?? 65536} step="1" bind:value={draft.data_disk_gib} required disabled={busy} /></label>
      </div>
      <label class="checkbox-label"><input type="checkbox" bind:checked={draft.enabled} disabled={busy} /> {t('Available for new instances')}</label>
      <div class="form-footer">
        <p class="muted">{t('Changes apply to future instances.')}</p>
        <div class="action-list">
          <button type="button" class="secondary" disabled={busy} onclick={closeDraft}>{t('Cancel')}</button>
          <button type="submit" class="primary" disabled={busy || !draft.name.trim() || (draft.enabled && !images.includes(draft.image))}>{t(busy ? 'Saving…' : 'Save')}</button>
        </div>
      </div>
    </form>
  </section>
{:else}
  <section class="panel" aria-label={t(pageTitles['templates'])}>
    {#if templates?.length}
      <div class="table-scroll">
        <table>
          <thead><tr><th>{t('Template name')}</th><th>{t('Size')}</th><th>{t('Root disk (GiB)')}</th><th>{t('Data disk (GiB)')}</th><th>{t('Status')}</th><th>{t('Actions')}</th></tr></thead>
          <tbody>
            {#each templates as template (template.id)}
              <tr>
                <td><strong>{t(template.name)}</strong><small>{template.image}</small></td>
                <td>{template.vcpus} vCPU · {template.memory_mib / 1024} GiB</td>
                <td>{template.root_disk_gib}</td>
                <td>{template.data_disk_gib}</td>
                <td><span class="pill" class:green={template.enabled && images.includes(template.image)}>{t(!template.enabled ? 'Disabled' : !images.includes(template.image) ? 'Unavailable' : 'Enabled')}</span></td>
                <td><button type="button" class="secondary" onclick={() => edit(template)} disabled={busy}>{t('Edit')}</button></td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {:else if templates}
      <p class="empty muted">{t('No instance templates yet.')}</p>
    {:else if !error}
      <p class="empty muted" role="status">{t('Loading templates…')}</p>
    {/if}
  </section>

  {#if workerCluster}
    <section class="panel">
      <div class="panel-heading"><h2>{t('Kubernetes worker releases')}</h2></div>
      <div class="create-form">
        {#if workerCluster.configured}
          <p>{workerCluster.node_pool} · {workerCluster.reachable ? workerCluster.version : t('Kubernetes API unavailable')}</p>
          <p>{t(workerCluster.worker_join_enabled ? 'Worker joining is configured.' : 'Worker joining is not configured.')}</p>
        {:else}
          <p>{t('Connect a Kubernetes cluster to manage worker groups.')}</p>
        {/if}
      </div>
      {#if workerReleases.length}
      <div class="table-scroll"><table>
        <thead><tr><th>{t('Template name')}</th><th>{t('Image')}</th><th>Kubernetes</th><th>OpenYurt</th></tr></thead>
        <tbody>
          {#each workerReleases as [id, release] (id)}
            <tr>
              <td><strong>{id}</strong></td>
              <td>{release.image}</td>
              <td>{release.kubernetes}</td>
              <td>{release.openyurt}</td>
            </tr>
          {/each}
        </tbody>
      </table></div>
      {:else}
        <p class="empty muted">{t('No Kubernetes worker releases published.')}</p>
      {/if}
    </section>
  {/if}
{/if}

<style>
  .checkbox-label { margin-top: 1rem; }
  .notice { margin-bottom: 1rem; }
</style>
