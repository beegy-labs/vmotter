<script>
  import CapacityMeter from '../../shared/ui/CapacityMeter.svelte';
  import MetricStrip from '../../shared/ui/MetricStrip.svelte';
  import PageHeader from '../../shared/ui/PageHeader.svelte';
  let { t, api, ui, management, error = $bindable() } = $props();
  let minCpuAllocation = $derived(ui?.min_cpu_allocation_percent ?? 100);
  let maxCpuAllocation = $derived(ui?.max_cpu_allocation_percent ?? 200);
  let capacities = $state([]);
  let capacityLoaded = $state(false);
  let capacityOffset = $state(0);
  let capacityQuery = $state('');
  const capacityPageSize = 25;
  let matchingCapacities = $derived(capacities.filter((worker) =>
    worker.name.toLowerCase().includes(capacityQuery.trim().toLowerCase())));
  const capacityStates = {
    collecting: 'Waiting for observation',
    failed: 'Collection failed',
    stale: 'Collection delayed',
  };
  let capacityRequest = 0;
  let nodeCpuDrafts = $state({});
  let nodeCpuUpdates = $state({});
  async function loadCapacity() {
    if (!connected || !management) return;
    const request = ++capacityRequest;
    try {
      const result = await api('/api/workers/capacity', { signal: AbortSignal.timeout(15000) });
      if (request === capacityRequest && connected) {
        capacities = result;
        capacityLoaded = true;
      }
    } catch (failure) {
      if (request === capacityRequest && connected) {
        error = failure.name === 'TimeoutError' ? 'Could not refresh node capacity.' : failure.message;
      }
    }
  }

  async function saveCpuAllocation(event, worker) {
    event.preventDefault();
    const { name } = worker;
    if (nodeCpuUpdates[name]?.saving) return;
    const percent = nodeCpuDrafts[name];
    if (!Number.isInteger(percent) || percent < minCpuAllocation || percent > maxCpuAllocation) return;
    nodeCpuUpdates[name] = { saving: true };
    try {
      const saved = await api(`/api/workers/${encodeURIComponent(name)}/cpu-allocation`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ percent }),
        signal: AbortSignal.timeout(6000)
      });
      if (!connected) return;
      capacityRequest += 1;
      if (saved.observation) {
        capacities = capacities.map((worker) => worker.name === name ? saved.observation : worker);
      }
      delete nodeCpuDrafts[name];
      nodeCpuUpdates[name] = { message: 'Saved' };
      void loadCapacity();
    } catch (failure) {
      if (connected) {
        nodeCpuUpdates[name] = {
          error: failure.name === 'TimeoutError' ? 'Could not confirm the vCPU update. Refresh and try again.' : failure.message
        };
      }
    }
  }


  import { onMount } from 'svelte';
  let connected = false;
  onMount(() => {
    connected = true;
    void loadCapacity();
    const timer = setInterval(loadCapacity, 30000);
    return () => {
      connected = false;
      clearInterval(timer);
    };
  });
</script>

<PageHeader>
  <div><h1>{t('vCPU allocation')}</h1><p class="muted">{t("Set the total vCPU allocation for each worker.")}</p></div>
  <button type="button" class="secondary" onclick={loadCapacity}>{t("Refresh")}</button>
</PageHeader>
<label class="inline-form">
  <span>{t('Search nodes')}</span>
  <input type="search" bind:value={capacityQuery} oninput={() => { capacityOffset = 0; }} />
</label>
<section class="node-list" aria-label={t("Registered nodes")}>
  {#each matchingCapacities.slice(capacityOffset, capacityOffset + capacityPageSize) as worker (worker.name)}
    <section class="panel">
      <div class="panel-heading"><h2>{worker.name}</h2></div>
      <form class="create-form node-form" onsubmit={(event) => saveCpuAllocation(event, worker)}>
        {#if capacityStates[worker.state] || worker.observed_at}
          <p class="muted">
            {#if capacityStates[worker.state]}{t(capacityStates[worker.state])}{/if}
            {#if worker.observed_at}
              {#if capacityStates[worker.state]} · {/if}
              {t('Last successful observation')} {new Date(worker.observed_at * 1000).toLocaleString()}
            {/if}
          </p>
        {/if}
        {#if worker.capacity}
          <MetricStrip>
            <div><dt>{t("Logical CPUs")}</dt><dd>{worker.capacity.total_vcpus}</dd></div>
            <div><dt>{t("VM vCPU budget")}</dt><dd>{worker.capacity.allocatable_vcpus}</dd></div>
            <div><dt>{t("Assigned vCPUs")}</dt><dd>{worker.capacity.allocated_vcpus}</dd></div>
            <div><dt>{t("Available vCPUs")}</dt><dd>{worker.capacity.available_vcpus}</dd></div>
          </MetricStrip>
          <CapacityMeter value={worker.capacity.allocated_vcpus} total={worker.capacity.allocatable_vcpus}
            label={t('Assigned vCPUs') + ' / ' + t('VM vCPU budget')} />
        {/if}
        <div class="inline-form">
          <span class="muted">{t('Saved value')} · {worker.cpu_allocation_percent}%</span>
          <label>{t("vCPU allocation (%)")}
            <input type="number" min={minCpuAllocation} max={maxCpuAllocation} step="1" required disabled={nodeCpuUpdates[worker.name]?.saving}
              value={Object.hasOwn(nodeCpuDrafts, worker.name) ? nodeCpuDrafts[worker.name] ?? '' : worker.cpu_allocation_percent}
              oninput={(event) => {
                nodeCpuDrafts[worker.name] = event.currentTarget.value ? event.currentTarget.valueAsNumber : null;
                delete nodeCpuUpdates[worker.name];
              }} />
          </label>
          <button type="submit" class="primary"
            disabled={nodeCpuUpdates[worker.name]?.saving || !Number.isInteger(nodeCpuDrafts[worker.name]) || nodeCpuDrafts[worker.name] === worker.cpu_allocation_percent}>{t(nodeCpuUpdates[worker.name]?.saving ? 'Saving…' : 'Save')}</button>
        </div>
        {#if nodeCpuUpdates[worker.name]?.error}
          <p class="error" role="alert">{t(nodeCpuUpdates[worker.name].error)}</p>
        {:else if nodeCpuUpdates[worker.name]?.message}
          <p class="notice" role="status">{t(nodeCpuUpdates[worker.name].message)}</p>
        {/if}
      </form>
    </section>
  {:else}
    <p class="muted">{t(capacityLoaded ? 'No matching resources' : 'Reading worker capacity…')}</p>
  {/each}
</section>
{#if matchingCapacities.length > capacityPageSize}
  <div class="inline-form">
    <button class="secondary" type="button" disabled={!capacityOffset}
      onclick={() => { capacityOffset -= capacityPageSize; }}>{t('Previous')}</button>
    <span>{capacityOffset + 1}–{Math.min(capacityOffset + capacityPageSize, matchingCapacities.length)} / {matchingCapacities.length}</span>
    <button class="secondary" type="button" disabled={capacityOffset + capacityPageSize >= matchingCapacities.length}
      onclick={() => { capacityOffset += capacityPageSize; }}>{t('Next')}</button>
  </div>
{/if}
