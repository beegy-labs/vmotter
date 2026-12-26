<script>
  import { onMount } from 'svelte';
  import OwnerSelect from '../identity/OwnerSelect.svelte';
  import { loadOwners } from '../identity/resource-owners.js';
  let { api, jobs, t } = $props();

  const modes = [
    ['legacy', 'Legacy query'],
    ['shadow', 'Legacy query and Monitor collection'],
    ['monitor', 'Monitor query'],
    ['disabled', 'Disabled'],
  ];

  let resourceType = $state('instance');
  let id = $state('');
  let project = $state('default');
  let owners = $state([]);
  let metrics = $state('legacy');
  let history = $state('legacy');
  let traffic = $state('legacy');
  let directEdge = $state(false);
  let serialLogs = $state(false);
  let rawSerialLogs = $state(false);
  let archive = $state(false);
  let busy = $state(false);
  let status = $state('');
  let ready = $state(false);
  let loadGeneration = 0;
  const options = { headers: { 'Content-Type': 'application/json' } };
  onMount(() => {
    loadOwners(api).then(result => { owners = result; }).catch(error => { status = t(error.message); });
  });

  function changed() {
    ready = false;
    status = '';
    loadGeneration++;
    busy = false;
  }

  async function load(event) {
    event.preventDefault();
    const generation = ++loadGeneration;
    busy = true;
    status = '';
    try {
      const input = new URLSearchParams({ resource_type: resourceType, resource_id: id.trim(), project_id: project.trim() });
      const { features } = await api('/api/monitor-capabilities?' + input.toString());
      if (generation !== loadGeneration) return;
      metrics = features.metrics;
      history = features.history;
      traffic = features.traffic;
      directEdge = !!features.direct_edge;
      serialLogs = features.logs === 'monitor';
      rawSerialLogs = features.raw_logs === 'monitor';
      archive = [metrics, history].some(mode => mode === 'monitor' || mode === 'shadow');
      ready = true;
    } catch (error) {
      if (generation === loadGeneration) status = error.message;
    } finally {
      if (generation === loadGeneration) busy = false;
    }
  }

  async function save(event) {
    event.preventDefault();
    const resource = resourceType === 'instance' ? 'instances/' : 'load-balancers/';
    const update = resourceType === 'instance' ? {
      metrics, history,
      store_metrics: archive || [metrics, history].some(mode => mode === 'monitor' || mode === 'shadow'),
      serial_logs: serialLogs, raw_serial_logs: serialLogs && rawSerialLogs,
    } : { traffic, direct_edge: directEdge };
    busy = true;
    status = '';
    try {
      await api('/api/settings/observation/' + resource + encodeURIComponent(id.trim()), {
        ...options, method: 'PUT', body: JSON.stringify(update),
      });
      status = 'Observation policy saved.';
    } catch (error) {
      status = error.message;
    } finally {
      busy = false;
    }
  }
</script>

<details class="panel setting">
  <summary>{t('Observation policy')}</summary>
  <form class="create-form" onsubmit={load}>
    <label>{t('Resource type')}
      <select bind:value={resourceType} onchange={changed} disabled={busy}>
        <option value="instance">{t('Virtual machine')}</option>
        <option value="load_balancer">{t('Load balancer')}</option>
      </select>
    </label>
    <OwnerSelect {owners} {t} bind:value={project} onchange={() => { id = ''; changed(); }} disabled={busy} />
    <label>{t('Resource ID')}
      <input bind:value={id} oninput={changed} list={resourceType === 'instance' ? 'observation-jobs' : undefined}
        required disabled={busy} />
    </label>
    <datalist id="observation-jobs">
      {#each jobs.filter(job => (job.project_id ?? 'default') === project && job.status === 'succeeded' && !job.deletion_state) as job (job.id)}
        <option value={job.id}>{job.name}</option>
      {/each}
    </datalist>
    <button class="secondary" disabled={busy || !owners.length}>{t('Load policy')}</button>
  </form>
  {#if ready}
    <form class="create-form" onsubmit={save}>
      {#if resourceType === 'instance'}
        <label>{t('Live metrics')}
          <select bind:value={metrics}>{#each modes as [key, name] (key)}<option value={key}>{t(name)}</option>{/each}</select>
        </label>
        <label>{t('Metrics history')}
          <select bind:value={history}>{#each modes as [key, name] (key)}<option value={key}>{t(name)}</option>{/each}</select>
        </label>
        <label><input type="checkbox" bind:checked={archive} /> {t('Allow metrics storage')}</label>
        <label><input type="checkbox" bind:checked={serialLogs} /> {t('Collect console diagnostics')}</label>
        <label><input type="checkbox" bind:checked={rawSerialLogs} disabled={!serialLogs} /> {t('Store redacted console text for audited access')}</label>
      {:else}
        <label>{t('Traffic history')}
          <select bind:value={traffic}>{#each modes as [key, name] (key)}<option value={key}>{t(name)}</option>{/each}</select>
        </label>
        <label><input type="checkbox" bind:checked={directEdge} /> {t('Collect directly from registered Edge services')}</label>
      {/if}
      <button class="primary" disabled={busy}>{t('Save observation policy')}</button>
    </form>
  {/if}
</details>
{#if status}<p role="status">{t(status)}</p>{/if}
